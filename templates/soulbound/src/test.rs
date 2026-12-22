use super::*;
use soroban_sdk::testutils::{AuthorizedFunction};
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::{symbol_short, Address, Env, IntoVal, String};

/// Non-Result entrypoints report failures as raw contract error codes.
fn contract_error(error: Error) -> soroban_sdk::Error {
    soroban_sdk::Error::from_contract_error(error as u32)
}

fn setup(env: &Env) -> (SoulboundContractClient<'_>, Address) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let contract_id = env.register(
        SoulboundContract,
        (
            admin.clone(),
            String::from_str(env, "Forge Soulbound"),
            String::from_str(env, "FSBT"),
        ),
    );
    (SoulboundContractClient::new(env, &contract_id), admin)
}

#[test]
fn metadata() {
    let env = Env::default();
    let (sbt, admin) = setup(&env);
    assert_eq!(sbt.name(), String::from_str(&env, "Forge Soulbound"));
    assert_eq!(sbt.symbol(), String::from_str(&env, "FSBT"));
    assert_eq!(sbt.admin(), admin);
}

#[test]
fn mint_and_owner_of() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");

    sbt.mint(&alice, &101, &uri);

    assert!(env.auths().iter().any(|(address, invocation)| {
        address == &_admin
            && invocation.function
                == AuthorizedFunction::Contract((
                    sbt.address.clone(),
                    symbol_short!("mint"),
                    (&alice, &101_u32, &uri).into_val(&env),
                ))
    }));

    assert_eq!(sbt.owner_of(&101), alice);
    assert_eq!(sbt.balance_of(&alice), 1);
    assert_eq!(sbt.token_uri(&101), uri);
}

#[test]
fn transfer_is_rejected() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");

    sbt.mint(&alice, &1, &uri);

    // Soulbound tokens can never be transferred, even by their owner.
    assert_eq!(
        sbt.try_transfer(&alice, &bob, &1).unwrap_err().unwrap(),
        contract_error(Error::NonTransferable)
    );
    assert_eq!(sbt.owner_of(&1), alice);
    assert_eq!(sbt.balance_of(&alice), 1);
    assert_eq!(sbt.balance_of(&bob), 0);
}

#[test]
fn mint_duplicate_token_fails_with_token_already_exists() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");
    let other_uri = String::from_str(&env, "https://example.com/sbt/other");

    sbt.mint(&alice, &1, &uri);
    assert_eq!(
        sbt.try_mint(&bob, &1, &other_uri).unwrap_err().unwrap(),
        contract_error(Error::TokenAlreadyExists)
    );
    assert_eq!(sbt.owner_of(&1), alice);
    assert_eq!(sbt.token_uri(&1), uri);
    assert_eq!(sbt.balance_of(&alice), 1);
    assert_eq!(sbt.balance_of(&bob), 0);
}

#[test]
fn burn() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");

    sbt.mint(&alice, &1, &uri);
    assert_eq!(sbt.balance_of(&alice), 1);

    sbt.burn(&alice, &1);
    assert_eq!(sbt.balance_of(&alice), 0);
}

#[test]
fn burned_token_queries_fail_with_token_not_found() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");

    sbt.mint(&alice, &1, &uri);
    sbt.burn(&alice, &1);

    // Token should no longer exist
    assert_eq!(
        sbt.try_owner_of(&1).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
    assert_eq!(
        sbt.try_token_uri(&1).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
}

#[test]
fn burn_by_non_owner_fails_with_not_authorized() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");

    sbt.mint(&alice, &1, &uri);
    assert_eq!(
        sbt.try_burn(&bob, &1).unwrap_err().unwrap(),
        contract_error(Error::NotAuthorized)
    );
    assert_eq!(sbt.owner_of(&1), alice);
    assert_eq!(sbt.balance_of(&alice), 1);
    assert_eq!(sbt.balance_of(&bob), 0);
}

#[test]
fn burn_missing_token_fails_with_token_not_found() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);

    assert_eq!(
        sbt.try_burn(&alice, &404).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
    assert_eq!(sbt.balance_of(&alice), 0);
}

#[test]
fn owner_of_missing_token_fails_with_token_not_found() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);

    assert_eq!(
        sbt.try_owner_of(&404).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
}

#[test]
fn token_uri_missing_token_fails_with_token_not_found() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);

    assert_eq!(
        sbt.try_token_uri(&404).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
}

#[test]
fn revoke_removes_token() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);
    let alice = Address::generate(&env);
    let uri = String::from_str(&env, "https://example.com/sbt/1");

    sbt.mint(&alice, &1, &uri);
    sbt.revoke(&1);

    assert_eq!(sbt.balance_of(&alice), 0);
    assert_eq!(
        sbt.try_owner_of(&1).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
    assert_eq!(
        sbt.try_token_uri(&1).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
}

#[test]
fn revoke_missing_token_fails_with_token_not_found() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);

    assert_eq!(
        sbt.try_revoke(&404).unwrap_err().unwrap(),
        contract_error(Error::TokenNotFound)
    );
}

#[test]
fn instance_storage_outlives_the_default_ttl() {
    let env = Env::default();
    let (sbt, _admin) = setup(&env);

    // Well past the default instance TTL, but within the extended one.
    env.ledger().with_mut(|li| li.sequence_number += 100_000);

    let alice = Address::generate(&env);
    sbt.mint(&alice, &1, &String::from_str(&env, "ipfs://badge-1"));
    assert_eq!(sbt.owner_of(&1), alice);

    let ttl = env.as_contract(&sbt.address, || env.storage().instance().get_ttl());
    assert!(
        ttl >= INSTANCE_TTL_THRESHOLD,
        "instance TTL was not extended: {}",
        ttl
    );
}

#[test]
fn propose_sets_pending_admin() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    assert_eq!(client.pending_admin(), Some(new_admin));
    assert_eq!(client.admin(), admin);
}

#[test]
fn pending_admin_can_accept() {
    let env = Env::default();
    let (client, _admin) = setup(&env);
    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    client.accept_admin();
    assert_eq!(client.admin(), new_admin);
    assert_eq!(client.pending_admin(), None);
}

#[test]
fn accept_admin_without_pending_fails_with_no_pending_admin() {
    let env = Env::default();
    let (client, _admin) = setup(&env);

    assert_eq!(
        client.try_accept_admin().unwrap_err().unwrap(),
        Error::NoPendingAdmin
    );
}

#[test]
fn admin_can_cancel_proposal() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    client.cancel_admin_proposal();
    assert_eq!(client.pending_admin(), None);
    assert_eq!(client.admin(), admin);
    assert_eq!(
        client.try_accept_admin().unwrap_err().unwrap(),
        Error::NoPendingAdmin
    );
}

#[test]
fn cancel_admin_proposal_without_pending_fails_with_no_pending_admin() {
    let env = Env::default();
    let (client, _admin) = setup(&env);

    assert_eq!(
        client.try_cancel_admin_proposal().unwrap_err().unwrap(),
        Error::NoPendingAdmin
    );
}

#[test]
#[should_panic(expected = "HostError")]
fn non_pending_address_cannot_accept() {
    use soroban_sdk::IntoVal as _;
    let env = Env::default();
    let admin = Address::generate(&env);
    let contract_id = env.register(
        SoulboundContract,
        (
            admin.clone(),
            String::from_str(&env, "Forge Soulbound"),
            String::from_str(&env, "FSBT"),
        ),
    );
    let client = SoulboundContractClient::new(&env, &contract_id);
    let new_admin = Address::generate(&env);
    // Authorize only the proposal; the pending admin's auth is never granted.
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "propose_admin",
            args: (new_admin.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.propose_admin(&new_admin);
    client.accept_admin();
}
