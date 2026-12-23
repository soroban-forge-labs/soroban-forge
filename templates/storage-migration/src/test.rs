extern crate std;

use super::*;
use soroban_sdk::{
    testutils::storage::{Instance as _, Persistent as _},
    testutils::{Address as _, Ledger as _},
    Env, String,
};

/// Deploy a fresh contract; the constructor sets it up in the v2 layout.
fn deploy(env: &Env, counter: u32, name: &str) -> (Address, Address) {
    let admin = Address::generate(env);
    let contract_id = env.register(
        StorageMigration,
        (admin.clone(), counter, String::from_str(env, name)),
    );
    (contract_id, admin)
}

/// A contract upgraded from v1: only the v1 counter and the admin (stored by
/// the v1 code) exist. Deploying runs the constructor, so the v2 keys it wrote
/// are removed again to reproduce the v1 layout.
fn deploy_v1(env: &Env, v1_counter: u32, in_persistent: bool) -> (Address, Address) {
    let (contract_id, admin) = deploy(env, 0, "unused");
    env.as_contract(&contract_id, || {
        let persistent = env.storage().persistent();
        persistent.remove(&DataKey::CounterV2);
        persistent.remove(&DataKey::NameV2);
        env.storage().instance().remove(&DataKey::Version);
        if in_persistent {
            persistent.set(&DataKey::CounterV1, &v1_counter);
        } else {
            env.storage()
                .instance()
                .set(&DataKey::CounterV1, &v1_counter);
        }
    });
    (contract_id, admin)
}

#[test]
fn test_constructor_sets_v2_state() {
    let env = Env::default();
    let (contract_id, _) = deploy(&env, 42, "Alice");
    let client = StorageMigrationClient::new(&env, &contract_id);

    assert_eq!(client.get_counter(), 42);
    assert_eq!(client.get_name(), String::from_str(&env, "Alice"));
    assert_eq!(client.version(), 2);
}

#[test]
fn test_constructor_stores_the_admin() {
    let env = Env::default();
    let (contract_id, admin) = deploy(&env, 0, "Alice");

    let stored: Address = env.as_contract(&contract_id, || {
        env.storage().instance().get(&DataKey::Admin).unwrap()
    });
    assert_eq!(stored, admin);
}

#[test]
fn test_increment() {
    let env = Env::default();
    let (contract_id, _) = deploy(&env, 10, "Bob");
    let client = StorageMigrationClient::new(&env, &contract_id);

    client.increment();
    client.increment();

    assert_eq!(client.get_counter(), 12);
}

#[test]
fn test_set_name() {
    let env = Env::default();
    let (contract_id, _) = deploy(&env, 0, "original");
    let client = StorageMigrationClient::new(&env, &contract_id);
    assert_eq!(client.get_name(), String::from_str(&env, "original"));

    let new_name = String::from_str(&env, "updated");
    client.set_name(&new_name);

    assert_eq!(client.get_name(), new_name);
}

#[test]
fn test_counter_overflow_is_rejected() {
    let env = Env::default();
    let (contract_id, _) = deploy(&env, u32::MAX, "max");
    let client = StorageMigrationClient::new(&env, &contract_id);

    assert_eq!(
        client.try_increment(),
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::CounterOverflow as u32
        )))
    );
    assert_eq!(client.get_counter(), u32::MAX);
}

#[test]
fn test_getters_do_not_migrate() {
    let env = Env::default();
    let (contract_id, _) = deploy_v1(&env, 100, false);
    let client = StorageMigrationClient::new(&env, &contract_id);

    // Reads already show the migrated values...
    assert_eq!(client.get_counter(), 100);
    assert_eq!(client.get_name(), String::from_str(&env, "migrated"));

    // ...but write nothing: the v1 layout is untouched.
    assert_eq!(client.version(), 1);
    env.as_contract(&contract_id, || {
        assert!(env.storage().instance().has(&DataKey::CounterV1));
        assert!(!env.storage().persistent().has(&DataKey::CounterV2));
        assert!(!env.storage().persistent().has(&DataKey::NameV2));
        assert!(!env.storage().instance().has(&DataKey::Version));
    });
}

#[test]
fn test_admin_migrate_moves_v1_data() {
    let env = Env::default();
    env.mock_all_auths();
    let (contract_id, admin) = deploy_v1(&env, 100, true);
    let client = StorageMigrationClient::new(&env, &contract_id);

    client.migrate();

    assert_eq!(
        env.auths(),
        std::vec![(
            admin,
            soroban_sdk::testutils::AuthorizedInvocation {
                function: soroban_sdk::testutils::AuthorizedFunction::Contract((
                    contract_id.clone(),
                    soroban_sdk::Symbol::new(&env, "migrate"),
                    soroban_sdk::vec![&env],
                )),
                sub_invocations: std::vec![],
            }
        )]
    );
    assert_eq!(client.version(), 2);
    assert_eq!(client.get_counter(), 100);
    assert_eq!(client.get_name(), String::from_str(&env, "migrated"));
    env.as_contract(&contract_id, || {
        assert!(!env.storage().persistent().has(&DataKey::CounterV1));
        assert!(!env.storage().instance().has(&DataKey::CounterV1));
    });
}

#[test]
fn test_migrate_requires_the_admin() {
    let env = Env::default();
    let (contract_id, _) = deploy_v1(&env, 5, false);
    let client = StorageMigrationClient::new(&env, &contract_id);

    // No authorization mocked: only the admin may migrate.
    assert!(client.try_migrate().is_err());
    assert_eq!(client.version(), 1);
}

#[test]
fn test_migrate_is_idempotent() {
    let env = Env::default();
    env.mock_all_auths();
    let (contract_id, _) = deploy_v1(&env, 50, false);
    let client = StorageMigrationClient::new(&env, &contract_id);

    client.migrate();
    client.increment();
    client.migrate();

    assert_eq!(client.get_counter(), 51);
    assert_eq!(client.version(), 2);
}

#[test]
fn test_state_change_migrates_lazily() {
    let env = Env::default();
    let (contract_id, _) = deploy_v1(&env, 100, false);
    let client = StorageMigrationClient::new(&env, &contract_id);

    let name = String::from_str(&env, "renamed");
    client.set_name(&name);

    assert_eq!(client.version(), 2);
    assert_eq!(client.get_counter(), 100);
    assert_eq!(client.get_name(), name);
}

#[test]
fn test_migration_preserves_v1_counter() {
    let env = Env::default();
    let (contract_id, _) = deploy_v1(&env, 999, false);
    let client = StorageMigrationClient::new(&env, &contract_id);

    client.increment();

    assert_eq!(client.get_counter(), 1000);
}

#[test]
fn test_migration_keeps_an_existing_name() {
    let env = Env::default();
    env.mock_all_auths();
    let (contract_id, _) = deploy_v1(&env, 7, false);
    let client = StorageMigrationClient::new(&env, &contract_id);
    let kept = String::from_str(&env, "kept");
    env.as_contract(&contract_id, || {
        env.storage().persistent().set(&DataKey::NameV2, &kept);
    });

    // The pending read and the migration both keep the stored name.
    assert_eq!(client.get_name(), kept);
    client.migrate();
    assert_eq!(client.get_name(), kept);
    assert_eq!(client.get_counter(), 7);
}

#[test]
fn test_migration_with_multiple_data_points() {
    let env = Env::default();
    let (contract_id, _) = deploy_v1(&env, 42, false);
    let client = StorageMigrationClient::new(&env, &contract_id);

    client.set_name(&String::from_str(&env, "first"));
    assert_eq!(client.get_counter(), 42);
    assert_eq!(client.get_name(), String::from_str(&env, "first"));

    client.increment();
    assert_eq!(client.get_counter(), 43);

    client.set_name(&String::from_str(&env, "second"));
    assert_eq!(client.get_name(), String::from_str(&env, "second"));
    assert_eq!(client.version(), 2);
}

#[test]
fn test_calls_without_any_state_fail_without_writing() {
    let env = Env::default();
    let (contract_id, _) = deploy(&env, 0, "unused");
    // Storage holding neither layout (no v1 counter, no version marker).
    env.as_contract(&contract_id, || {
        env.storage().persistent().remove(&DataKey::CounterV2);
        env.storage().persistent().remove(&DataKey::NameV2);
        env.storage().instance().remove(&DataKey::Version);
    });
    let client = StorageMigrationClient::new(&env, &contract_id);
    let not_initialized = soroban_sdk::Error::from_contract_error(Error::NotInitialized as u32);

    assert_eq!(client.try_get_counter(), Err(Ok(not_initialized)));
    assert_eq!(client.try_get_name(), Err(Ok(not_initialized)));
    assert_eq!(client.try_increment(), Err(Ok(not_initialized)));
    assert_eq!(client.version(), 0);
}

#[test]
fn test_storage_survives_ledger_advance_past_default_ttl() {
    let env = Env::default();
    let (contract_id, _) = deploy(&env, 42, "Alice");
    let client = StorageMigrationClient::new(&env, &contract_id);
    let name = String::from_str(&env, "Alice");

    env.as_contract(&contract_id, || {
        assert!(env.storage().instance().get_ttl() >= INSTANCE_TTL_THRESHOLD);
        assert!(
            env.storage().persistent().get_ttl(&DataKey::CounterV2) >= PERSISTENT_TTL_THRESHOLD
        );
        assert!(env.storage().persistent().get_ttl(&DataKey::NameV2) >= PERSISTENT_TTL_THRESHOLD);
    });

    // Past the test environment's default TTL (4096 ledgers); ours is 30 days.
    env.ledger().with_mut(|li| li.sequence_number += 10_000);
    assert_eq!(client.get_counter(), 42);
    assert_eq!(client.get_name(), name);

    // State changes extend TTLs again.
    client.increment();
    assert_eq!(client.get_counter(), 43);
    let updated_name = String::from_str(&env, "Bob");
    client.set_name(&updated_name);

    env.ledger().with_mut(|li| li.sequence_number += 20_000);
    assert_eq!(client.get_counter(), 43);
    assert_eq!(client.get_name(), updated_name);
}

#[test]
fn test_migrated_storage_survives_ledger_advance() {
    let env = Env::default();
    env.mock_all_auths();
    let (contract_id, _) = deploy_v1(&env, 100, true);
    let client = StorageMigrationClient::new(&env, &contract_id);

    client.migrate();
    env.ledger().with_mut(|li| li.sequence_number += 10_000);

    assert_eq!(client.get_counter(), 100);
    assert_eq!(client.get_name(), String::from_str(&env, "migrated"));
    client.increment();
    assert_eq!(client.get_counter(), 101);
}
