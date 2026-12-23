extern crate std;

use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::{Address as _, Events as _, MockAuth, MockAuthInvoke};
use soroban_sdk::{
    map, testutils::Ledger, token::StellarAssetClient, token::TokenClient, vec, Address, Env,
    IntoVal, Map, Symbol, Val, Vec,
};

struct Tok<'a> {
    address: Address,
    client: TokenClient<'a>,
    admin: StellarAssetClient<'a>,
}

fn cerr(e: Error) -> soroban_sdk::Error {
    soroban_sdk::Error::from_contract_error(e as u32)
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

fn setup(env: &Env) -> (FaucetContractClient<'_>, Tok<'_>, Address, u64) {
    env.mock_all_auths();

    let start_ts = 1_000_000;
    env.ledger().with_mut(|li| li.timestamp = start_ts);

    let token = make_token(env);
    let admin = Address::generate(env);
    let amount_per_claim = 100_i128;
    let cooldown_seconds = 3600_u64;

    let contract_id = env.register(FaucetContract, ());
    let contract = FaucetContractClient::new(env, &contract_id);

    contract.initialize(&admin, &token.address, &amount_per_claim, &cooldown_seconds);

    token.admin.mint(&admin, &1_000_000);
    contract.fund(&1_000_000);

    (contract, token, admin, start_ts)
}

#[test]
fn dispense_transfers_fixed_amount() {
    let env = Env::default();
    let (contract, token, _admin, _start_ts) = setup(&env);

    let user = Address::generate(&env);
    let claimed = contract.claim(&user);
    assert_eq!(env.auths()[0].0, user);

    assert_eq!(claimed, 100);
    assert_eq!(token.client.balance(&user), 100);
}

#[test]
fn admin_entrypoints_record_the_admin_authorization() {
    let env = Env::default();
    let (contract, token, admin, _start_ts) = setup(&env);
    // setup() already moved the admin's whole balance into the faucet.
    token.admin.mint(&admin, &1);
    contract.fund(&1);
    assert_eq!(env.auths()[0].0, admin);
    contract.propose_admin(&admin);
    assert_eq!(env.auths()[0].0, admin);
    contract.cancel_admin_proposal();
    assert_eq!(env.auths()[0].0, admin);
    contract.set_params(&50, &60);
    assert_eq!(env.auths()[0].0, admin);
    contract.withdraw(&1);
    assert_eq!(env.auths()[0].0, admin);
}

#[test]
fn second_claim_after_cooldown_succeeds() {
    let env = Env::default();
    let (contract, token, _admin, start_ts) = setup(&env);

    let user = Address::generate(&env);
    contract.claim(&user);

    env.ledger().with_mut(|li| li.timestamp = start_ts + 3600);
    contract.claim(&user);

    assert_eq!(token.client.balance(&user), 200);
}

#[test]
#[should_panic]
fn claim_before_cooldown_rejected() {
    let env = Env::default();
    let (contract, _token, _admin, start_ts) = setup(&env);

    let user = Address::generate(&env);
    contract.claim(&user);

    env.ledger().with_mut(|li| li.timestamp = start_ts + 1000);
    contract.claim(&user);
}

#[test]
fn set_params_rejects_cooldown_above_max() {
    let env = Env::default();
    let (contract, _token, _admin, _start_ts) = setup(&env);

    let result = contract.try_set_params(&50, &(MAX_COOLDOWN_SECONDS + 1));
    assert_eq!(result, Err(Ok(cerr(Error::CooldownTooLarge))));
}

#[test]
fn initialize_rejects_cooldown_above_max() {
    let env = Env::default();
    env.mock_all_auths();
    let token = make_token(&env);
    let admin = Address::generate(&env);
    let contract_id = env.register(FaucetContract, ());
    let contract = FaucetContractClient::new(&env, &contract_id);

    let result = contract.try_initialize(&admin, &token.address, &100, &(MAX_COOLDOWN_SECONDS + 1));
    assert_eq!(result, Err(Ok(cerr(Error::CooldownTooLarge))));
}

#[test]
fn claim_with_max_cooldown_near_u64_max_does_not_trap() {
    let env = Env::default();
    let (contract, token, _admin, _start_ts) = setup(&env);

    // A cooldown at the upper bound is accepted.
    contract.set_params(&100, &MAX_COOLDOWN_SECONDS);

    // Claim close to u64::MAX so that `last_claim + cooldown` would
    // overflow a plain addition on the next attempt.
    env.ledger().with_mut(|li| li.timestamp = u64::MAX - 10);
    let user = Address::generate(&env);
    contract.claim(&user);
    assert_eq!(token.client.balance(&user), 100);

    // A repeat claim must be refused with a contract error, not a host trap.
    let result = contract.try_claim(&user);
    assert_eq!(result, Err(Ok(cerr(Error::CooldownNotElapsed))));
    assert_eq!(token.client.balance(&user), 100);
}

#[test]
fn cooldown_is_per_address() {
    let env = Env::default();
    let (contract, token, _admin, _start_ts) = setup(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    contract.claim(&alice);
    contract.claim(&bob);

    assert_eq!(token.client.balance(&alice), 100);
    assert_eq!(token.client.balance(&bob), 100);
}

#[test]
#[should_panic]
fn initialize_twice_is_rejected() {
    let env = Env::default();
    let (contract, token, admin, _start_ts) = setup(&env);
    contract.initialize(&admin, &token.address, &100, &3600);
}

#[test]
fn an_attacker_cannot_reinitialize_to_drain_the_faucet() {
    let env = Env::default();
    let (contract, token, _admin, _start_ts) = setup(&env);
    let attacker = Address::generate(&env);

    // Whole balance per claim, no cooldown.
    let result = contract.try_initialize(&attacker, &token.address, &1_000_000, &0);
    assert!(result.is_err(), "re-initialization must fail");

    // The original limits still apply: one claim pays 100, and a second claim
    // before the cooldown is refused.
    assert_eq!(contract.claim(&attacker), 100);
    assert!(contract.try_claim(&attacker).is_err());
    assert_eq!(token.client.balance(&attacker), 100);
}

// --- two-step admin handover -------------------------------------------------

#[test]
fn propose_then_accept_hands_over_admin() {
    let env = Env::default();
    let (contract, token, _admin, _start_ts) = setup(&env);
    let new_admin = Address::generate(&env);

    contract.propose_admin(&new_admin);
    assert_eq!(contract.pending_admin(), Some(new_admin.clone()));

    contract.accept_admin();
    assert_eq!(contract.pending_admin(), None);

    // The new admin can now withdraw the faucet's funds.
    contract.withdraw(&400);
    assert_eq!(token.client.balance(&new_admin), 400);
}

#[test]
fn propose_and_accept_publish_events() {
    let env = Env::default();
    let (contract, _token, _admin, _start_ts) = setup(&env);
    let new_admin = Address::generate(&env);

    contract.propose_admin(&new_admin);
    assert!(!env.events().all().events().is_empty());
    contract.accept_admin();
    assert!(!env.events().all().events().is_empty());
}

#[test]
fn cancel_clears_pending_admin() {
    let env = Env::default();
    let (contract, token, admin, _start_ts) = setup(&env);
    let new_admin = Address::generate(&env);

    contract.propose_admin(&new_admin);
    contract.cancel_admin_proposal();
    assert_eq!(contract.pending_admin(), None);

    // The original admin is untouched.
    contract.withdraw(&100);
    assert_eq!(token.client.balance(&admin), 100);
}

#[test]
#[should_panic(expected = "no pending admin")]
fn accept_after_cancel_fails() {
    let env = Env::default();
    let (contract, _token, _admin, _start_ts) = setup(&env);
    let new_admin = Address::generate(&env);

    contract.propose_admin(&new_admin);
    contract.cancel_admin_proposal();
    contract.accept_admin();
}

#[test]
#[should_panic(expected = "Auth")]
fn non_pending_address_cannot_accept() {
    let env = Env::default();
    let (contract, _token, _admin, _start_ts) = setup(&env);
    let new_admin = Address::generate(&env);
    let stranger = Address::generate(&env);

    contract.propose_admin(&new_admin);

    // Only the stranger authorizes; the contract requires `new_admin`.
    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &contract.address,
            fn_name: "accept_admin",
            args: ().into_val(&env),
            sub_invokes: &[],
        },
    }]);
    contract.accept_admin();
}

#[test]
#[test]
fn instance_storage_outlives_the_default_ttl() {
    let env = Env::default();
    let (contract, _token, _admin, _start_ts) = setup(&env);

    // Well past the default instance TTL, but within the extended one.
    env.ledger().with_mut(|li| li.sequence_number += 100_000);

    contract.set_params(&50, &60);

    let ttl = env.as_contract(&contract.address, || env.storage().instance().get_ttl());
    assert!(
        ttl >= INSTANCE_TTL_THRESHOLD,
        "instance TTL was not extended: {}",
        ttl
    );
}

/// Assert that the contract's only event from the last call has these topics
/// and data. Events from other contracts, such as the token, are ignored.
fn assert_own_event(env: &Env, id: &Address, topics: impl IntoVal<Env, Vec<Val>>, data: Val) {
    let expected = (id.clone(), topics.into_val(env), data);
    assert_eq!(
        env.events().all().filter_by_contract(id),
        vec![env, expected]
    );
}

#[test]
fn fund_claim_withdraw_and_set_params_publish_events() {
    let env = Env::default();
    let (contract, token, admin, _start_ts) = setup(&env);
    let id = contract.address.clone();
    let user = Address::generate(&env);
    let amount_data = |amount: i128| -> Val {
        let data: Map<Symbol, i128> = map![&env, (Symbol::new(&env, "amount"), amount)];
        data.into_val(&env)
    };

    token.admin.mint(&admin, &500);
    contract.fund(&500);
    assert_own_event(
        &env,
        &id,
        (Symbol::new(&env, "funded"), admin.clone()),
        amount_data(500),
    );

    contract.claim(&user);
    assert_own_event(
        &env,
        &id,
        (Symbol::new(&env, "claimed"), user),
        amount_data(100),
    );

    contract.withdraw(&400);
    assert_own_event(
        &env,
        &id,
        (Symbol::new(&env, "withdrawn"), admin.clone()),
        amount_data(400),
    );

    contract.set_params(&50, &60);
    let params: Map<Symbol, Val> = map![
        &env,
        (
            Symbol::new(&env, "amount_per_claim"),
            50_i128.into_val(&env)
        ),
        (Symbol::new(&env, "cooldown_seconds"), 60_u64.into_val(&env))
    ];
    assert_own_event(
        &env,
        &id,
        (Symbol::new(&env, "params_updated"), admin),
        params.into_val(&env),
    );
}
