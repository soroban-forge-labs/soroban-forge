extern crate std;

use super::*;
use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::{token::StellarAssetClient, token::TokenClient, Address, Env};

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

fn setup(env: &Env) -> (WrappedAssetContractClient<'_>, Tok<'_>) {
    env.mock_all_auths();

    let token = make_token(env);
    let contract_id = env.register(WrappedAssetContract, (token.address.clone(),));
    let contract = WrappedAssetContractClient::new(env, &contract_id);

    (contract, token)
}

#[test]
fn wrap_mints_1_to_1_and_locks_underlying() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let user = Address::generate(&env);
    token.admin.mint(&user, &1_000);

    let total = contract.wrap(&user, &400);

    assert_eq!(total, 400);
    assert_eq!(contract.balance_of(&user), 400);
    assert_eq!(contract.total_supply(), 400);
    assert_eq!(token.client.balance(&user), 600);
    assert_eq!(token.client.balance(&contract.address), 400);
}

#[test]
fn unwrap_burns_1_to_1_and_releases_underlying() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let user = Address::generate(&env);
    token.admin.mint(&user, &1_000);
    contract.wrap(&user, &400);

    let total = contract.unwrap(&user, &150);

    assert_eq!(total, 250);
    assert_eq!(contract.balance_of(&user), 250);
    assert_eq!(contract.total_supply(), 250);
    assert_eq!(token.client.balance(&user), 750);
    assert_eq!(token.client.balance(&contract.address), 250);
}

#[test]
fn full_wrap_and_unwrap_round_trips_conserve_balance() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let user = Address::generate(&env);
    token.admin.mint(&user, &1_000);

    contract.wrap(&user, &1_000);
    assert_eq!(token.client.balance(&user), 0);
    assert_eq!(contract.total_supply(), 1_000);

    contract.unwrap(&user, &1_000);
    assert_eq!(token.client.balance(&user), 1_000);
    assert_eq!(contract.total_supply(), 0);
    assert_eq!(contract.balance_of(&user), 0);
    assert_eq!(token.client.balance(&contract.address), 0);
}

#[test]
fn total_supply_always_matches_locked_underlying() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    token.admin.mint(&alice, &1_000);
    token.admin.mint(&bob, &1_000);

    contract.wrap(&alice, &300);
    contract.wrap(&bob, &500);
    contract.unwrap(&alice, &100);

    assert_eq!(contract.total_supply(), 700);
    assert_eq!(token.client.balance(&contract.address), 700);
}

#[test]
fn wrap_overflowing_total_supply_returns_overflow_error() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    token.admin.mint(&alice, &i128::MAX);
    token.admin.mint(&bob, &1);

    contract.wrap(&alice, &i128::MAX);
    assert_eq!(contract.total_supply(), i128::MAX);

    let result = contract.try_wrap(&bob, &1);
    assert_eq!(
        result,
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::Overflow as u32
        )))
    );
    assert_eq!(contract.total_supply(), i128::MAX);
    assert_eq!(contract.balance_of(&bob), 0);
}

#[test]
fn wrap_overflowing_balance_returns_overflow_error() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    token.admin.mint(&alice, &i128::MAX);
    token.admin.mint(&bob, &1);

    contract.wrap(&alice, &i128::MAX);
    // Move a single unit to bob so his balance is 1, then have him wrap
    // i128::MAX - 1 more: the total supply fits, but his balance would not.
    let wrapper_token = TokenClient::new(&env, &contract.address);
    wrapper_token.transfer(&alice, &bob, &1);
    assert_eq!(contract.balance_of(&bob), 1);

    token.admin.mint(&bob, &(i128::MAX - 1));
    let result = contract.try_wrap(&bob, &(i128::MAX - 1));
    assert_eq!(
        result,
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::Overflow as u32
        )))
    );
    assert_eq!(contract.balance_of(&bob), 1);
}

#[test]
#[should_panic]
fn unwrap_more_than_balance_fails() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let user = Address::generate(&env);
    token.admin.mint(&user, &1_000);
    contract.wrap(&user, &100);

    contract.unwrap(&user, &200);
}

#[test]
#[should_panic]
fn initialize_twice_panics() {
    let env = Env::default();
    let (contract, token) = setup(&env);
    contract.initialize(&token.address);
}

#[test]
#[should_panic]
fn initialize_with_different_token_fails_after_setup() {
    let env = Env::default();
    let (contract, _token) = setup(&env);
    let other_token = make_token(&env);
    contract.initialize(&other_token.address);
}

#[test]
fn sep41_transfer_and_allowance_work_on_wrapped_balance() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let spender = Address::generate(&env);
    token.admin.mint(&alice, &1_000);

    contract.wrap(&alice, &500);
    assert_eq!(contract.balance(&alice), 500);

    let wrapper_token = TokenClient::new(&env, &contract.address);
    wrapper_token.transfer(&alice, &bob, &200);
    assert_eq!(contract.balance(&alice), 300);
    assert_eq!(contract.balance(&bob), 200);

    wrapper_token.approve(&alice, &spender, &150, &1_000);
    assert_eq!(wrapper_token.allowance(&alice, &spender), 150);

    wrapper_token.transfer_from(&spender, &alice, &bob, &100);
    assert_eq!(contract.balance(&alice), 200);
    assert_eq!(contract.balance(&bob), 300);
    assert_eq!(wrapper_token.allowance(&alice, &spender), 50);

    // Bob can unwrap the wrapped tokens he received via transfer.
    contract.unwrap(&bob, &300);
    assert_eq!(contract.balance(&bob), 0);
    assert_eq!(token.client.balance(&bob), 300);
}

#[test]
fn instance_ttl_is_extended_by_state_changing_calls() {
    let env = Env::default();
    let (contract, token) = setup(&env);

    let user = Address::generate(&env);
    token.admin.mint(&user, &1_000);

    // Each hop is far beyond the default instance TTL, so the contract
    // instance is only alive because the previous call extended it.
    let hop = BALANCE_TTL - 100;
    for _ in 0..3 {
        // The underlying SAC is a separate contract; keep it alive too.
        env.as_contract(&token.address, || {
            env.storage().instance().extend_ttl(hop * 2, hop * 2);
        });
        env.ledger().with_mut(|li| li.sequence_number += hop);
        contract.wrap(&user, &100);
    }

    assert_eq!(contract.total_supply(), 300);
    assert_eq!(contract.balance_of(&user), 300);
}

#[test]
fn token_ops_publish_contractevents() {
    use soroban_sdk::testutils::Events as _;
    use soroban_sdk::{symbol_short, vec, IntoVal};
    let env = Env::default();
    let (contract, token) = setup(&env);
    let id = contract.address.clone();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let spender = Address::generate(&env);
    token.admin.mint(&alice, &1_000);
    contract.wrap(&alice, &500);
    let wrapper = TokenClient::new(&env, &id);

    wrapper.approve(&alice, &spender, &150, &1_000);
    let expected = (
        id.clone(),
        (symbol_short!("approve"), alice.clone(), spender.clone()).into_val(&env),
        (150_i128, 1_000_u32).into_val(&env),
    );
    assert_eq!(all_events(&env), vec![&env, expected]);

    wrapper.transfer(&alice, &bob, &100);
    let expected = (
        id.clone(),
        (symbol_short!("transfer"), alice.clone(), bob.clone()).into_val(&env),
        100_i128.into_val(&env),
    );
    assert_eq!(all_events(&env), vec![&env, expected]);

    wrapper.transfer_from(&spender, &alice, &bob, &50);
    let expected = (
        id.clone(),
        (symbol_short!("transfer"), alice.clone(), bob.clone()).into_val(&env),
        50_i128.into_val(&env),
    );
    assert_eq!(all_events(&env), vec![&env, expected]);

    wrapper.burn(&alice, &20);
    let expected = (
        id.clone(),
        (symbol_short!("burn"), alice.clone()).into_val(&env),
        20_i128.into_val(&env),
    );
    assert_eq!(all_events(&env), vec![&env, expected]);

    wrapper.burn_from(&spender, &alice, &30);
    let expected = (
        id.clone(),
        (symbol_short!("burn"), alice.clone()).into_val(&env),
        30_i128.into_val(&env),
    );
    assert_eq!(all_events(&env), vec![&env, expected]);
}

#[test]
fn wrap_and_unwrap_publish_underlying_transfer_events() {
    use soroban_sdk::testutils::Events as _;
    use soroban_sdk::{symbol_short, IntoVal};
    let env = Env::default();
    let (contract, token) = setup(&env);
    let alice = Address::generate(&env);
    token.admin.mint(&alice, &1_000);

    contract.wrap(&alice, &400);
    // The SAC adds the asset name as a fourth topic, so compare the first three.
    let (contract_id, topics, data) = all_events(&env).last().unwrap();
    assert_eq!(contract_id, token.address);
    assert_eq!(
        topics.slice(0..3),
        (
            symbol_short!("transfer"),
            alice.clone(),
            contract.address.clone()
        )
            .into_val(&env)
    );
    assert_eq!(
        <i128 as soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>::try_from_val(&env, &data)
            .unwrap(),
        400
    );

    contract.unwrap(&alice, &150);
    // The SAC adds the asset name as a fourth topic, so compare the first three.
    let (contract_id, topics, data) = all_events(&env).last().unwrap();
    assert_eq!(contract_id, token.address);
    assert_eq!(
        topics.slice(0..3),
        (
            symbol_short!("transfer"),
            contract.address.clone(),
            alice.clone()
        )
            .into_val(&env)
    );
    assert_eq!(
        <i128 as soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>::try_from_val(&env, &data)
            .unwrap(),
        150
    );
}

/// Authorization tests (#1007).
mod auth_tests {
    use super::*;
    use soroban_sdk::testutils::{Address as _, Ledger as _};
    use soroban_sdk::{token::StellarAssetClient, token::TokenClient, Address, Env, IntoVal};

    fn assert_signer(env: &Env, expected: &Address) {
        assert!(env.auths().iter().any(|(address, _)| address == expected));
    }

    #[test]
    fn authorization_entries_name_the_expected_signer() {
        let env = Env::default();
        let (contract, token) = setup(&env);
        let alice = Address::generate(&env);
        let bob = Address::generate(&env);
        let spender = Address::generate(&env);
        token.admin.mint(&alice, &1_000);

        contract.wrap(&alice, &500);
        assert_signer(&env, &alice);
        contract.unwrap(&alice, &100);
        assert_signer(&env, &alice);

        let wrapper = TokenClient::new(&env, &contract.address);
        wrapper.transfer(&alice, &bob, &100);
        assert_signer(&env, &alice);
        wrapper.approve(&bob, &spender, &50, &1_000);
        assert_signer(&env, &bob);
        wrapper.transfer_from(&spender, &bob, &alice, &25);
        assert_signer(&env, &spender);
        wrapper.burn(&alice, &10);
        assert_signer(&env, &alice);
        wrapper.burn_from(&spender, &bob, &10);
        assert_signer(&env, &spender);
    }

    #[test]
    #[should_panic(expected = "HostError")]
    fn wrong_signer_cannot_wrap() {
        let env = Env::default();
        let token = make_token(&env);
        let contract_id = env.register(WrappedAssetContract, (token.address.clone(),));
        let contract = WrappedAssetContractClient::new(&env, &contract_id);
        let wrong = Address::generate(&env);
        let user = Address::generate(&env);
        env.mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &wrong,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &contract_id,
                fn_name: "wrap",
                args: (user.clone(), 10i128).into_val(&env),
                sub_invokes: &[],
            },
        }]);
        contract.wrap(&user, &10);
    }
}
