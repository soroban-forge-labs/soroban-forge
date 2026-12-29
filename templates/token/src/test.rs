extern crate std;

use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::Address as _; // minor: keep import explicit
use soroban_sdk::testutils::{AuthorizedFunction, AuthorizedInvocation};
use soroban_sdk::testutils::{Events as _, Ledger};
use soroban_sdk::{symbol_short, vec, Address, Env, IntoVal, String, Val, Vec};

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

/// Assert that the last invocation published exactly one event from the token,
/// with these topics and data.
fn assert_event(env: &Env, token: &TokenContractClient<'_>, topics: Vec<Val>, data: Val) {
    assert_eq!(
        all_events(&env),
        vec![env, (token.address.clone(), topics, data)]
    );
}

fn setup(env: &Env) -> (TokenContractClient<'_>, Address) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let contract_id = env.register(
        TokenContract,
        (
            admin.clone(),
            7u32,
            String::from_str(env, "Forge Token"),
            String::from_str(env, "FORGE"),
        ),
    );
    (TokenContractClient::new(env, &contract_id), admin)
}

#[test]
fn metadata() {
    let env = Env::default();
    let (token, admin) = setup(&env);
    assert_eq!(token.decimals(), 7);
    assert_eq!(token.name(), String::from_str(&env, "Forge Token"));
    assert_eq!(token.symbol(), String::from_str(&env, "FORGE"));
    assert_eq!(token.admin(), admin);
}

#[test]
fn mint_and_transfer() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    token.mint(&alice, &1000);
    assert_eq!(token.balance(&alice), 1000);
    assert_eq!(token.balance(&bob), 0);

    token.transfer(&alice, &bob, &400);
    assert_eq!(token.balance(&alice), 600);
    assert_eq!(token.balance(&bob), 400);
}

#[test]
fn approve_and_transfer_from() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);

    token.mint(&alice, &1000);
    token.approve(&alice, &bob, &500, &200);
    assert_eq!(token.allowance(&alice, &bob), 500);

    token.transfer_from(&bob, &alice, &carol, &300);
    assert_eq!(token.balance(&alice), 700);
    assert_eq!(token.balance(&carol), 300);
    assert_eq!(token.allowance(&alice, &bob), 200);
}

#[test]
fn burn() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    let alice = Address::generate(&env);

    token.mint(&alice, &1000);
    token.burn(&alice, &250);
    assert_eq!(token.balance(&alice), 750);
}

#[test]
#[should_panic]
fn transfer_more_than_balance_panics() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    token.mint(&alice, &10);
    token.transfer(&alice, &bob, &11);
}

#[test]
#[should_panic]
fn transfer_from_beyond_allowance_panics() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    token.mint(&alice, &1000);
    token.approve(&alice, &bob, &100, &200);
    token.transfer_from(&bob, &alice, &bob, &101);
}

#[test]
fn admin_handover_propose_and_accept() {
    let env = Env::default();
    let (token, admin) = setup(&env);
    let new_admin = Address::generate(&env);

    token.propose_admin(&new_admin);
    // Admin is unchanged until the proposal is accepted.
    assert_eq!(token.admin(), admin);

    token.accept_admin();
    assert_eq!(token.admin(), new_admin);

    // The new admin can mint; the proposal is cleared.
    let alice = Address::generate(&env);
    token.mint(&alice, &5);
    assert_eq!(token.balance(&alice), 5);
}

#[test]
#[should_panic]
fn accept_without_proposal_panics() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    token.accept_admin();
}

#[test]
#[should_panic]
fn accept_by_non_pending_address_fails() {
    let env = Env::default();
    let (token, _admin) = setup(&env);
    let new_admin = Address::generate(&env);
    token.propose_admin(&new_admin);

    // Only the pending admin's auth satisfies accept_admin.
    env.set_auths(&[]);
    token.accept_admin();
}

#[test]
#[should_panic]
fn cancel_clears_proposal() {
    let env = Env::default();
    let (token, admin) = setup(&env);
    let new_admin = Address::generate(&env);
    token.propose_admin(&new_admin);
    token.cancel_admin_proposal();
    assert_eq!(token.admin(), admin);

    // Nothing left to accept.
    token.accept_admin();
}

#[test]
fn instance_storage_outlives_the_default_ttl() {
    let env = Env::default();
    let (token, _admin) = setup(&env);

    // Well past the default instance TTL, but within the extended one.
    env.ledger().with_mut(|li| li.sequence_number += 100_000);

    let alice = Address::generate(&env);
    token.mint(&alice, &1_000);
    assert_eq!(token.balance(&alice), 1_000);

    let ttl = env.as_contract(&token.address, || env.storage().instance().get_ttl());
    assert!(
        ttl >= INSTANCE_TTL_THRESHOLD,
        "instance TTL was not extended: {}",
        ttl
    );
}

#[test]
fn mint_publishes_exact_event() {
    let env = Env::default();
    let (token, admin) = setup(&env);
    let to = Address::generate(&env);

    token.mint(&to, &1_000);
    assert_event(
        &env,
        &token,
        (symbol_short!("mint"), admin, to).into_val(&env),
        1_000i128.into_val(&env),
    );
}

#[test]
fn approve_publishes_exact_event() {
    let env = Env::default();
    let (token, _) = setup(&env);
    let from = Address::generate(&env);
    let spender = Address::generate(&env);

    token.approve(&from, &spender, &500, &200);
    assert_event(
        &env,
        &token,
        (symbol_short!("approve"), from, spender).into_val(&env),
        (500i128, 200u32).into_val(&env),
    );
}

#[test]
fn transfer_publishes_exact_event() {
    let env = Env::default();
    let (token, _) = setup(&env);
    let from = Address::generate(&env);
    let to = Address::generate(&env);
    token.mint(&from, &100);

    token.transfer(&from, &to, &40);
    assert_event(
        &env,
        &token,
        (symbol_short!("transfer"), from, to).into_val(&env),
        40i128.into_val(&env),
    );
}

#[test]
fn transfer_from_publishes_exact_event() {
    let env = Env::default();
    let (token, _) = setup(&env);
    let from = Address::generate(&env);
    let spender = Address::generate(&env);
    let to = Address::generate(&env);
    token.mint(&from, &100);
    token.approve(&from, &spender, &60, &200);

    token.transfer_from(&spender, &from, &to, &25);
    assert_event(
        &env,
        &token,
        (symbol_short!("transfer"), from, to).into_val(&env),
        25i128.into_val(&env),
    );
}

#[test]
fn burn_publishes_exact_event() {
    let env = Env::default();
    let (token, _) = setup(&env);
    let from = Address::generate(&env);
    token.mint(&from, &100);

    token.burn(&from, &10);
    assert_event(
        &env,
        &token,
        (symbol_short!("burn"), from).into_val(&env),
        10i128.into_val(&env),
    );
}

#[test]
fn burn_from_publishes_exact_event() {
    let env = Env::default();
    let (token, _) = setup(&env);
    let from = Address::generate(&env);
    let spender = Address::generate(&env);
    token.mint(&from, &100);
    token.approve(&from, &spender, &40, &200);

    token.burn_from(&spender, &from, &20);
    assert_event(
        &env,
        &token,
        (symbol_short!("burn"), from).into_val(&env),
        20i128.into_val(&env),
    );
}

#[test]
fn propose_admin_publishes_exact_event() {
    let env = Env::default();
    let (token, admin) = setup(&env);
    let new_admin = Address::generate(&env);

    token.propose_admin(&new_admin);
    assert_event(
        &env,
        &token,
        (symbol_short!("propose"), admin).into_val(&env),
        new_admin.into_val(&env),
    );
}

#[test]
fn cancel_admin_proposal_publishes_exact_event() {
    let env = Env::default();
    let (token, admin) = setup(&env);
    let new_admin = Address::generate(&env);
    token.propose_admin(&new_admin);

    token.cancel_admin_proposal();
    assert_event(
        &env,
        &token,
        (symbol_short!("cancel"), admin).into_val(&env),
        ().into_val(&env),
    );
}

#[test]
fn accept_admin_publishes_exact_event() {
    let env = Env::default();
    let (token, old_admin) = setup(&env);
    let new_admin = Address::generate(&env);
    token.propose_admin(&new_admin);

    token.accept_admin();
    assert_event(
        &env,
        &token,
        (symbol_short!("accept"), old_admin).into_val(&env),
        new_admin.into_val(&env),
    );
}

/// Authorization tests (#1007).
mod auth_tests {
    use super::*;
    use soroban_sdk::testutils::storage::Instance as _;
    use soroban_sdk::testutils::Address as _; // minor: keep import explicit
    use soroban_sdk::testutils::{Events as _, Ledger};
    use soroban_sdk::{symbol_short, vec, Address, Env, IntoVal, String, Val, Vec};

    fn assert_auth(
        env: &Env,
        address: &Address,
        client: &TokenContractClient<'_>,
        name: soroban_sdk::Symbol,
        args: soroban_sdk::Vec<Val>,
    ) {
        assert_eq!(
            env.auths(),
            std::vec![(
                address.clone(),
                AuthorizedInvocation {
                    function: AuthorizedFunction::Contract((client.address.clone(), name, args)),
                    sub_invocations: std::vec![],
                },
            )]
        );
    }

    #[test]
    fn authorization_entries_name_the_expected_signer() {
        let env = Env::default();
        let (token, admin) = setup(&env);
        let alice = Address::generate(&env);
        let bob = Address::generate(&env);
        let spender = Address::generate(&env);

        token.mint(&alice, &1000);
        assert_auth(
            &env,
            &admin,
            &token,
            symbol_short!("mint"),
            (alice.clone(), 1000i128).into_val(&env),
        );
        token.transfer(&alice, &bob, &100);
        assert_auth(
            &env,
            &alice,
            &token,
            symbol_short!("transfer"),
            (alice.clone(), bob.clone(), 100i128).into_val(&env),
        );
        token.approve(&alice, &spender, &500, &200);
        assert_auth(
            &env,
            &alice,
            &token,
            symbol_short!("approve"),
            (alice.clone(), spender.clone(), 500i128, 200u32).into_val(&env),
        );
        token.transfer_from(&spender, &alice, &bob, &50);
        assert_auth(
            &env,
            &spender,
            &token,
            soroban_sdk::Symbol::new(&env, "transfer_from"),
            (spender.clone(), alice.clone(), bob.clone(), 50i128).into_val(&env),
        );
        token.burn(&alice, &10);
        assert_auth(
            &env,
            &alice,
            &token,
            symbol_short!("burn"),
            (alice.clone(), 10i128).into_val(&env),
        );
        token.burn_from(&spender, &alice, &20);
        assert_auth(
            &env,
            &spender,
            &token,
            symbol_short!("burn_from"),
            (spender.clone(), alice.clone(), 20i128).into_val(&env),
        );

        let new_admin = Address::generate(&env);
        token.propose_admin(&new_admin);
        assert_auth(
            &env,
            &admin,
            &token,
            soroban_sdk::Symbol::new(&env, "propose_admin"),
            (new_admin.clone(),).into_val(&env),
        );
        token.accept_admin();
        assert_auth(
            &env,
            &new_admin,
            &token,
            soroban_sdk::Symbol::new(&env, "accept_admin"),
            ().into_val(&env),
        );
        token.propose_admin(&admin);
        token.cancel_admin_proposal();
        assert_auth(
            &env,
            &new_admin,
            &token,
            soroban_sdk::Symbol::new(&env, "cancel_admin_proposal"),
            ().into_val(&env),
        );
    }

    #[test]
    #[should_panic(expected = "HostError")]
    fn wrong_signer_cannot_mint() {
        let env = Env::default();
        let admin = Address::generate(&env);
        let contract_id = env.register(
            TokenContract,
            (
                admin.clone(),
                7u32,
                String::from_str(&env, "Forge Token"),
                String::from_str(&env, "FORGE"),
            ),
        );
        let token = TokenContractClient::new(&env, &contract_id);
        let wrong = Address::generate(&env);
        let recipient = Address::generate(&env);
        env.mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &wrong,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &contract_id,
                fn_name: "mint",
                args: (recipient.clone(), 10i128).into_val(&env),
                sub_invokes: &[],
            },
        }]);
        token.mint(&recipient, &10);
    }
}

#[test]
fn total_supply_tracks_mint_burn_and_burn_from() {
    let env = Env::default();
    let (token, _) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let spender = Address::generate(&env);

    assert_eq!(token.total_supply(), 0);
    token.mint(&alice, &1_000);
    assert_eq!(token.total_supply(), 1_000);

    token.transfer(&alice, &bob, &250);
    assert_eq!(token.total_supply(), 1_000);

    token.burn(&alice, &300);
    assert_eq!(token.total_supply(), 700);
    assert_eq!(token.balance(&alice), 450);

    token.approve(&bob, &spender, &100, &200);
    token.burn_from(&spender, &bob, &100);
    assert_eq!(token.total_supply(), 600);
    assert_eq!(token.balance(&bob), 150);
}
