extern crate std;

use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::{Address as _, Ledger as _, MockAuth, MockAuthInvoke};
use soroban_sdk::testutils::{AuthorizedFunction, AuthorizedInvocation};
use soroban_sdk::xdr::{ScErrorCode, ScErrorType};
use soroban_sdk::{symbol_short, Address, Bytes, BytesN, Env, IntoVal, Symbol, TryIntoVal};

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

fn assert_auth(
    env: &Env,
    address: &Address,
    client: &UpgradeableContractClient<'_>,
    name: soroban_sdk::Symbol,
    args: soroban_sdk::Vec<soroban_sdk::Val>,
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

fn setup(env: &Env) -> (UpgradeableContractClient<'_>, Address) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let contract_id = env.register(UpgradeableContract, (admin.clone(),));
    (UpgradeableContractClient::new(env, &contract_id), admin)
}

/// Upload empty WASM to get a valid hash for testing.
/// In test mode the host accepts empty WASM blobs (see `soroban-env-host`'s
/// `upload_contract_wasm` — the `testutils` feature allows zero-byte payloads).
fn test_wasm_hash(env: &Env) -> BytesN<32> {
    env.deployer().upload_contract_wasm(Bytes::new(env))
}

#[test]
fn constructor_sets_admin() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    assert_eq!(client.admin(), admin);
}

#[test]
fn version_starts_at_one() {
    let env = Env::default();
    let (client, _admin) = setup(&env);
    assert_eq!(client.version(), 1);
}

#[test]
fn admin_can_upgrade() {
    let env = Env::default();
    let (client, _admin) = setup(&env);
    let wasm_hash = test_wasm_hash(&env);
    client.upgrade(&wasm_hash);
}

#[test]
fn upgrade_emits_event_with_new_wasm_hash() {
    let env = Env::default();
    let (client, _admin) = setup(&env);
    let wasm_hash = test_wasm_hash(&env);

    client.upgrade(&wasm_hash);

    // #[contractevent] publishes the snake_case name, then the #[topic] fields.
    let found = all_events(&env).iter().any(|(_contract, topics, _data)| {
        let name: Result<Symbol, _> = topics.get(0).unwrap().try_into_val(&env);
        let hash: Result<BytesN<32>, _> = topics
            .get(1)
            .map(|t| t.try_into_val(&env))
            .unwrap_or(Err(soroban_sdk::ConversionError.into()));
        name == Ok(Symbol::new(&env, "upgraded")) && hash == Ok(wasm_hash.clone())
    });
    assert!(found, "expected an Upgraded event to be published");
}

#[test]
fn upgrade_bumps_version() {
    let env = Env::default();
    let (client, _admin) = setup(&env);
    let wasm_hash = test_wasm_hash(&env);

    assert_eq!(client.version(), 1);
    client.upgrade(&wasm_hash);
    assert_eq!(client.version(), 2);
}

#[test]
fn upgraded_contract_runs_and_preserves_state() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    let wasm_hash = test_wasm_hash(&env);

    assert_eq!(client.version(), 1);
    assert_eq!(client.admin(), admin);

    client.upgrade(&wasm_hash);

    // Post-upgrade reads and state-mutating calls continue to execute against
    // the upgraded contract instance with existing state intact.
    assert_eq!(client.version(), 2);
    assert_eq!(client.admin(), admin);

    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    assert_eq!(client.pending_admin(), Some(new_admin.clone()));
    client.accept_admin();
    assert_eq!(client.admin(), new_admin);
    assert_eq!(client.pending_admin(), None);

    // New admin can perform a subsequent upgrade.
    client.upgrade(&wasm_hash);
    assert_eq!(client.version(), 3);

    // Previous admin is rejected after handover.
    env.mock_auths(&[MockAuth {
        address: &admin,
        invoke: &MockAuthInvoke {
            contract: &client.address,
            fn_name: "upgrade",
            args: (wasm_hash.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert_eq!(
        client.try_upgrade(&wasm_hash),
        Err(Ok(soroban_sdk::Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction,
        )))
    );
    assert_eq!(client.version(), 3);
}

#[test]
fn non_admin_cannot_upgrade() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let stranger = Address::generate(&env);
    let contract_id = env.register(UpgradeableContract, (admin.clone(),));
    let client = UpgradeableContractClient::new(&env, &contract_id);
    let wasm_hash = test_wasm_hash(&env);

    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "upgrade",
            args: (wasm_hash.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    assert_eq!(
        client.try_upgrade(&wasm_hash),
        Err(Ok(soroban_sdk::Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction,
        )))
    );
    assert_eq!(client.version(), 1);
    assert_eq!(client.admin(), admin);
}

#[test]
fn upgrade_with_unregistered_wasm_fails() {
    let env = Env::default();
    let (client, _admin) = setup(&env);
    let missing_hash = BytesN::from_array(&env, &[0xAB; 32]);

    // The host rejects the unknown hash; its exact error code varies by SDK version.
    assert!(client.try_upgrade(&missing_hash).is_err());
    assert_eq!(client.version(), 1);
}

#[test]
fn non_admin_cannot_propose_admin() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let stranger = Address::generate(&env);
    let contract_id = env.register(UpgradeableContract, (admin.clone(),));
    let client = UpgradeableContractClient::new(&env, &contract_id);

    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "propose_admin",
            args: (stranger.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    assert_eq!(
        client.try_propose_admin(&stranger),
        Err(Ok(soroban_sdk::Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction,
        )))
    );
    assert_eq!(client.pending_admin(), None);
    assert_eq!(client.admin(), admin);
}

#[test]
fn accept_and_cancel_without_pending_admin_fail_with_no_pending_admin() {
    let env = Env::default();
    let (client, _admin) = setup(&env);

    assert_eq!(client.try_accept_admin(), Err(Ok(Error::NoPendingAdmin)));
    assert_eq!(
        client.try_cancel_admin_proposal(),
        Err(Ok(Error::NoPendingAdmin))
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
fn admin_can_cancel_proposal() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    client.cancel_admin_proposal();
    assert_eq!(client.pending_admin(), None);
    assert_eq!(client.admin(), admin);
    assert_eq!(
        client.try_accept_admin().unwrap_err(),
        Ok(Error::NoPendingAdmin)
    );
}

#[test]
#[should_panic(expected = "HostError")]
fn non_pending_address_cannot_accept() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let contract_id = env.register(UpgradeableContract, (admin.clone(),));
    let client = UpgradeableContractClient::new(&env, &contract_id);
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

fn instance_ttl(env: &Env, client: &UpgradeableContractClient<'_>) -> u32 {
    env.as_contract(&client.address, || env.storage().instance().get_ttl())
}

#[test]
fn instance_storage_survives_past_the_default_ttl() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    let default_ttl = env.ledger().get().min_persistent_entry_ttl;
    // Inspect before advancing so recording-mode auto-restore cannot mask an expired entry.
    assert!(instance_ttl(&env, &client) > default_ttl);

    env.ledger()
        .with_mut(|li| li.sequence_number += default_ttl + 1);

    assert_eq!(client.admin(), admin);
    assert_eq!(client.version(), 1);

    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    assert!(instance_ttl(&env, &client) >= INSTANCE_TTL_THRESHOLD);
    client.accept_admin();
    assert_eq!(client.admin(), new_admin);

    client.upgrade(&test_wasm_hash(&env));
    assert_eq!(client.version(), 2);
    assert!(instance_ttl(&env, &client) >= INSTANCE_TTL_THRESHOLD);
}

#[test]
fn authorization_entries_name_the_expected_signer() {
    let env = Env::default();
    let (client, admin) = setup(&env);
    let new_admin = Address::generate(&env);
    client.propose_admin(&new_admin);
    assert_auth(
        &env,
        &admin,
        &client,
        soroban_sdk::Symbol::new(&env, "propose_admin"),
        (new_admin.clone(),).into_val(&env),
    );
    client.accept_admin();
    assert_auth(
        &env,
        &new_admin,
        &client,
        soroban_sdk::Symbol::new(&env, "accept_admin"),
        ().into_val(&env),
    );
    client.propose_admin(&admin);
    client.cancel_admin_proposal();
    assert_auth(
        &env,
        &new_admin,
        &client,
        soroban_sdk::Symbol::new(&env, "cancel_admin_proposal"),
        ().into_val(&env),
    );
    let hash = test_wasm_hash(&env);
    client.upgrade(&hash);
    assert_auth(
        &env,
        &new_admin,
        &client,
        symbol_short!("upgrade"),
        (hash,).into_val(&env),
    );
}

#[test]
#[should_panic(expected = "HostError")]
fn wrong_signer_cannot_upgrade() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let contract_id = env.register(UpgradeableContract, (admin,));
    let client = UpgradeableContractClient::new(&env, &contract_id);
    let wrong = Address::generate(&env);
    let hash = BytesN::from_array(&env, &[0; 32]);
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &wrong,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "upgrade",
            args: (hash.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.upgrade(&hash);
}
