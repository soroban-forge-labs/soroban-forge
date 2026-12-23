extern crate std;

use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::Address as _;
use soroban_sdk::testutils::Events as _;
use soroban_sdk::{
    testutils::Ledger, token::StellarAssetClient, token::TokenClient, Address, Env, IntoVal,
};

/// Every event published so far as `(contract, topics, data)` tuples.
///
/// soroban-sdk 26 returns XDR events from `env.events().all()`; this converts
/// them back to the tuple form these tests compare against.
#[allow(dead_code)]
fn all_events(
    env: &soroban_sdk::Env,
) -> soroban_sdk::Vec<(
    soroban_sdk::Address,
    soroban_sdk::Vec<soroban_sdk::Val>,
    soroban_sdk::Val,
)> {
    use soroban_sdk::testutils::Events as _;
    use soroban_sdk::{xdr, Address, TryFromVal, Val};
    let mut out = soroban_sdk::Vec::new(env);
    for event in env.events().all().events() {
        let Some(contract_id) = &event.contract_id else {
            continue;
        };
        let xdr::ContractEventBody::V0(body) = &event.body;
        let contract =
            Address::try_from_val(env, &xdr::ScAddress::Contract(contract_id.clone())).unwrap();
        let mut topics = soroban_sdk::Vec::new(env);
        for topic in body.topics.iter() {
            topics.push_back(Val::try_from_val(env, topic).unwrap());
        }
        let data = Val::try_from_val(env, &body.data).unwrap();
        out.push_back((contract, topics, data));
    }
    out
}

fn assert_signer(env: &Env, expected: &Address) {
    assert!(env.auths().iter().any(|(address, _)| address == expected));
}

struct Tok<'a> {
    address: Address,
    client: TokenClient<'a>,
    admin: StellarAssetClient<'a>,
}

fn make_token(env: &Env) -> Tok<'_> {
    let issuer = Address::generate(env);
    let sac = env.register_stellar_asset_contract_v2(issuer);
    let address = sac.address();
    Tok {
        client: TokenClient::new(env, &address),
        admin: StellarAssetClient::new(env, &address),
        address,
    }
}

fn setup(env: &Env) -> (VestingContractClient<'_>, Tok<'_>, Address, Address, u64) {
    env.mock_all_auths();

    // Pin a known ledger timestamp for deterministic tests.
    let start_ts = 1_000_000;
    env.ledger().with_mut(|li| li.timestamp = start_ts);

    let token = make_token(env);
    let admin = Address::generate(env);
    let beneficiary = Address::generate(env);
    let cliff_duration = 1000_u64; // 1000 seconds
    let vesting_duration = 4000_u64; // 4000 seconds

    let contract_id = env.register(
        VestingContract,
        (
            admin.clone(),
            token.address.clone(),
            beneficiary.clone(),
            cliff_duration,
            vesting_duration,
            100_000i128,
        ),
    );
    let contract = VestingContractClient::new(env, &contract_id);

    (contract, token, admin, beneficiary, start_ts)
}

#[test]
fn pre_cliff_nothing_claimable() {
    let env = Env::default();
    let (contract, token, admin, _beneficiary, start_ts) = setup(&env);

    // Fund the contract.
    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Jump to just before the cliff — nothing should be vested.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 999);
    assert_eq!(contract.get_vested_amount(), 0);
    assert_eq!(contract.get_claimable_amount(), 0);

    // The claim should revert.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(std::boxed::Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        contract.claim();
    }));
    std::panic::set_hook(prev_hook);
    assert!(result.is_err());
}

#[test]
fn mid_schedule_partial_claim() {
    let env = Env::default();
    let (contract, token, admin, beneficiary, start_ts) = setup(&env);

    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Jump to halfway through the vesting period.
    // Cliff ends at start_ts + 1000, duration is 4000, so end = start_ts + 5000.
    // Halfway through vesting = start_ts + 1000 + 2000 = start_ts + 3000.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 3000);
    let vested = contract.get_vested_amount();
    let claimable = contract.get_claimable_amount();

    // Should be exactly 50% vested (2000 / 4000 * 100_000 = 50_000).
    assert_eq!(vested, 50_000);
    assert_eq!(claimable, 50_000);

    // Claim and verify transfer.
    let claimed = contract.claim();
    assert_eq!(claimed, 50_000);

    let balance = token.client.balance(&beneficiary);
    assert_eq!(balance, 50_000);

    // After claiming, claimable should be 0.
    assert_eq!(contract.get_claimable_amount(), 0);
}

#[test]
fn full_release_after_end() {
    let env = Env::default();
    let (contract, token, admin, beneficiary, start_ts) = setup(&env);

    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Jump past the full vesting end.
    // End = start_ts + 1000 + 4000 = start_ts + 5000.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 6000);
    assert_eq!(contract.get_vested_amount(), 100_000);
    assert_eq!(contract.get_claimable_amount(), 100_000);

    let claimed = contract.claim();
    // Events cover only the latest top-level call, so count them now.
    let published = env
        .events()
        .all()
        .filter_by_contract(&contract.address)
        .events()
        .len();
    assert_eq!(claimed, 100_000);
    // Transfer + claim events from the claim invocation.
    assert_eq!(env.events().all().events().len(), 2);
    assert_eq!(token.client.balance(&beneficiary), 100_000);
    // claim published one event.
    assert_eq!(published, 1);
}

#[test]
fn multiple_partial_claims() {
    let env = Env::default();
    let (contract, token, admin, beneficiary, start_ts) = setup(&env);

    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Claim at 25% vesting.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 2000);
    // 1000 / 4000 * 100_000 = 25_000
    assert_eq!(contract.claim(), 25_000);
    assert_eq!(token.client.balance(&beneficiary), 25_000);

    // Claim at 75% vesting (cumulative).
    env.ledger().with_mut(|li| li.timestamp = start_ts + 4000);
    // 3000 / 4000 * 100_000 = 75_000, minus 25_000 claimed = 50_000
    assert_eq!(contract.claim(), 50_000);
    assert_eq!(token.client.balance(&beneficiary), 75_000);

    // Claim final 25%.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 6000);
    assert_eq!(contract.claim(), 25_000);
    assert_eq!(token.client.balance(&beneficiary), 100_000);
}

#[test]
#[should_panic]
fn double_claim_fails() {
    let env = Env::default();
    let (contract, token, admin, _beneficiary, start_ts) = setup(&env);

    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Claim everything after full release.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 6000);
    contract.claim();

    // Second claim should fail.
    contract.claim();
}

#[test]
fn claim_pre_cliff_fails_with_nothing_to_claim() {
    let env = Env::default();
    let (contract, token, admin, _beneficiary, start_ts) = setup(&env);

    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Stay pre-cliff — nothing is claimable yet.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 500);
    assert_eq!(
        contract.try_claim(),
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::NothingToClaim as u32
        )))
    );
}

#[test]
fn claim_after_revoke_fails_with_nothing_to_claim() {
    let env = Env::default();
    let (contract, token, admin, beneficiary, start_ts) = setup(&env);

    token.admin.mint(&admin, &100_000);
    contract.fund();

    // Halfway through vesting, revoke the unvested half and claim the
    // vested half. After that, nothing remains claimable.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 3000);
    assert_eq!(contract.revoke(), 50_000);
    assert_eq!(contract.claim(), 50_000);
    assert_eq!(token.client.balance(&beneficiary), 50_000);
    assert_eq!(contract.get_claimable_amount(), 0);

    // Even after the original schedule would have ended, claiming again
    // fails with the specific contract error.
    env.ledger().with_mut(|li| li.timestamp = start_ts + 6000);
    assert_eq!(
        contract.try_claim(),
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::NothingToClaim as u32
        )))
    );
}

#[test]
#[should_panic]
fn fund_twice_is_rejected() {
    let env = Env::default();
    let (contract, token, admin, _beneficiary, _start_ts) = setup(&env);
    token.admin.mint(&admin, &200_000);
    contract.fund();
    contract.fund();
}

#[test]
fn admin_can_revoke_unvested_tokens() {
    let env = Env::default();
    let (contract, token, admin, beneficiary, start_ts) = setup(&env);
    token.admin.mint(&admin, &100_000);
    contract.fund();

    env.ledger().with_mut(|li| li.timestamp = start_ts + 3000);
    let revoked = contract.revoke();
    // Events cover only the latest top-level call, so count them now.
    let published = env
        .events()
        .all()
        .filter_by_contract(&contract.address)
        .events()
        .len();
    assert_eq!(revoked, 50_000);
    // Transfer + revoke events from the revoke invocation.
    assert_eq!(env.events().all().events().len(), 2);
    assert_eq!(token.client.balance(&admin), 50_000);
    // revoke published one event.
    assert_eq!(published, 1);

    let claimed = contract.claim();
    assert_eq!(claimed, 50_000);
    assert_eq!(token.client.balance(&beneficiary), 50_000);
}

#[test]
fn instance_storage_outlives_the_default_ttl() {
    let env = Env::default();
    let (contract, _token, _admin, _beneficiary, start_ts) = setup(&env);

    // Well past the default instance TTL, but within the extended one.
    env.ledger().with_mut(|li| {
        li.sequence_number += 100_000;
        li.timestamp = start_ts + 3000; // past the cliff, half-vested
    });

    // Unfunded, so revoking touches only the vesting contract's own storage.
    let unvested = contract.revoke();
    assert_eq!(unvested, 50_000);
    assert_eq!(contract.get_vested_amount(), 50_000);

    let ttl = env.as_contract(&contract.address, || env.storage().instance().get_ttl());
    assert!(
        ttl >= INSTANCE_TTL_THRESHOLD,
        "instance TTL was not extended: {}",
        ttl
    );
}

#[test]
fn vested_amount_does_not_overflow_for_huge_grant_over_long_duration() {
    let env = Env::default();
    env.mock_all_auths();

    let start_ts = 1_000_000;
    env.ledger().with_mut(|li| li.timestamp = start_ts);

    let admin = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let token = make_token(&env);

    // A grant near i128::MAX vested linearly over ~4 years.
    let huge_amount = i128::MAX - 1;
    let cliff_duration = 0_u64;
    let vesting_duration = 4 * 365 * 24 * 60 * 60_u64; // ~4 years in seconds

    let contract_id = env.register(
        VestingContract,
        (
            admin.clone(),
            token.address.clone(),
            beneficiary.clone(),
            cliff_duration,
            vesting_duration,
            huge_amount,
        ),
    );
    let contract = VestingContractClient::new(&env, &contract_id);

    // Halfway through the schedule, roughly half should be vested. This
    // calculation used to overflow u128 and trap before the fix.
    env.ledger()
        .with_mut(|li| li.timestamp = start_ts + vesting_duration / 2);
    let vested = contract.get_vested_amount();
    assert!(vested > 0 && vested < huge_amount);

    // Fully vested at the end of the schedule.
    env.ledger()
        .with_mut(|li| li.timestamp = start_ts + vesting_duration);
    assert_eq!(contract.get_vested_amount(), huge_amount);
}

#[test]
fn admin_handover_propose_and_accept() {
    let env = Env::default();
    let (contract, _token, admin, _b, _ts) = setup(&env);
    let new_admin = Address::generate(&env);
    contract.propose_admin(&new_admin);
    assert_eq!(
        env.events()
            .all()
            .filter_by_contract(&contract.address)
            .events()
            .len(),
        1
    );
    assert_eq!(contract.pending_admin(), Some(new_admin.clone()));
    assert_eq!(contract.admin(), admin);
    contract.accept_admin();
    assert_eq!(
        env.events()
            .all()
            .filter_by_contract(&contract.address)
            .events()
            .len(),
        1
    );
    assert_eq!(contract.admin(), new_admin);
    assert_eq!(contract.pending_admin(), None);
}

#[test]
fn admin_can_cancel_proposal() {
    let env = Env::default();
    let (contract, _token, admin, _b, _ts) = setup(&env);
    let new_admin = Address::generate(&env);
    contract.propose_admin(&new_admin);
    contract.cancel_admin_proposal();
    assert_eq!(contract.pending_admin(), None);
    assert_eq!(contract.admin(), admin);
    assert!(contract.try_accept_admin().is_err());
}

#[test]
fn authorization_entries_name_the_expected_signer() {
    let env = Env::default();
    let (contract, token, admin, beneficiary, start_ts) = setup(&env);
    token.admin.mint(&admin, &100_000);
    contract.fund();
    assert_signer(&env, &admin);

    env.ledger().with_mut(|li| li.timestamp = start_ts + 3000);
    contract.claim();
    assert_signer(&env, &beneficiary);
    contract.revoke();
    assert_signer(&env, &admin);

    let new_admin = Address::generate(&env);
    contract.propose_admin(&new_admin);
    assert_signer(&env, &admin);
    contract.accept_admin();
    assert_signer(&env, &new_admin);
    contract.propose_admin(&admin);
    contract.cancel_admin_proposal();
    assert_signer(&env, &new_admin);
}

#[test]
#[should_panic(expected = "HostError")]
fn wrong_signer_cannot_fund() {
    let env = Env::default();
    let token = make_token(&env);
    let admin = Address::generate(&env);
    let contract_id = env.register(
        VestingContract,
        (
            admin.clone(),
            token.address.clone(),
            Address::generate(&env),
            1000u64,
            4000u64,
            100_000i128,
        ),
    );
    let contract = VestingContractClient::new(&env, &contract_id);
    let wrong = Address::generate(&env);
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &wrong,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "fund",
            args: ().into_val(&env),
            sub_invokes: &[],
        },
    }]);
    contract.fund();
}

#[test]
#[should_panic(expected = "HostError")]
fn non_pending_address_cannot_accept() {
    let env = Env::default();
    let (contract, _token, admin, _b, _ts) = setup(&env);
    let new_admin = Address::generate(&env);
    // Authorize only the proposal; the pending admin's auth is never granted.
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract.address,
            fn_name: "propose_admin",
            args: (new_admin.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    contract.propose_admin(&new_admin);
    contract.accept_admin();
}
