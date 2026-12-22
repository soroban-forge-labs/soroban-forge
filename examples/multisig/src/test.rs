#![cfg(test)]

use soroban_sdk::testutils::Events as _;
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use rand::thread_rng;
use soroban_sdk::auth::ContractContext;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::BytesN as _;
use soroban_sdk::testutils::Ledger as _;
extern crate std;

use soroban_sdk::{symbol_short, vec, Address, IntoVal};

fn contract_err(error: AccError) -> Result<soroban_sdk::Error, soroban_sdk::InvokeError> {
    Ok(soroban_sdk::Error::from_contract_error(error as u32))
}

fn generate_keys(env: &Env, n: usize) -> Vec<BytesN<32>> {
    // Keys sorted by public key so tests can build correctly ordered
    // signature vectors easily.
    let mut raw: std::vec::Vec<SigningKey> = (0..n)
        .map(|_| SigningKey::generate(&mut thread_rng()))
        .collect();
    raw.sort_by_key(|k| k.verifying_key().to_bytes());
    KEYS.with(|k| *k.borrow_mut() = raw.clone());
    let mut out = Vec::new(env);
    for k in &raw {
        out.push_back(BytesN::from_array(env, &k.verifying_key().to_bytes()));
    }
    out
}

std::thread_local! {
    static KEYS: std::cell::RefCell<std::vec::Vec<SigningKey>> =
        std::cell::RefCell::new(std::vec::Vec::new());
}

fn sign(env: &Env, key_index: usize, payload: &BytesN<32>) -> AccSignature {
    KEYS.with(|k| {
        let keys = k.borrow();
        let key = &keys[key_index];
        AccSignature {
            public_key: BytesN::from_array(env, &key.verifying_key().to_bytes()),
            signature: BytesN::from_array(
                env,
                &key.sign(payload.to_array().as_slice()).to_bytes(),
            ),
        }
    })
}

fn token_transfer_context(env: &Env) -> Context {
    Context::Contract(ContractContext {
        contract: Address::generate(env),
        fn_name: symbol_short!("transfer"),
        args: ((), (), 100_i128).into_val(env),
    })
}

fn self_admin_context(env: &Env, account: &Address) -> Context {
    Context::Contract(ContractContext {
        contract: account.clone(),
        fn_name: symbol_short!("set_thres"),
        args: (2u32,).into_val(env),
    })
}

fn setup(env: &Env, n: usize, threshold: u32) -> Address {
    let signers = generate_keys(env, n);
    env.register(MultisigContract, (signers, threshold))
}

use soroban_sdk::testutils::Address as _;

/// Every event published so far as `(contract, topics, data)` tuples.
///
/// soroban-sdk 26 returns XDR events from `env.events().all()`; this converts
/// them back to the tuple form these tests compare against.
#[allow(dead_code)]
fn all_events(
    env: &soroban_sdk::Env,
) -> soroban_sdk::Vec<(soroban_sdk::Address, soroban_sdk::Vec<soroban_sdk::Val>, soroban_sdk::Val)> {
    use soroban_sdk::testutils::Events as _;
    use soroban_sdk::{xdr, Address, TryFromVal, Val};
    let mut out = soroban_sdk::Vec::new(env);
    for event in env.events().all().events() {
        let Some(contract_id) = &event.contract_id else { continue };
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


#[test]
fn meets_threshold_passes() {
    let env = Env::default();
    let account = setup(&env, 3, 2);
    let payload = BytesN::random(&env);
    let signatures = vec![&env, sign(&env, 0, &payload), sign(&env, 1, &payload)];
    env.try_invoke_contract_check_auth::<AccError>(
        &account,
        &payload,
        signatures.into_val(&env),
        &vec![&env, token_transfer_context(&env)],
    )
    .unwrap();
}

#[test]
fn below_threshold_fails() {
    let env = Env::default();
    let account = setup(&env, 3, 2);
    let payload = BytesN::random(&env);
    let signatures = vec![&env, sign(&env, 0, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            signatures.into_val(&env),
            &vec![&env, token_transfer_context(&env)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::NotEnoughSigners
    );
}

#[test]
fn unknown_signer_fails() {
    let env = Env::default();
    let account = setup(&env, 2, 1);
    // Overwrite the key registry with a stranger's key.
    let _other_keys = generate_keys(&env, 1);
    let payload = BytesN::random(&env);
    let signatures = vec![&env, sign(&env, 0, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            signatures.into_val(&env),
            &vec![&env, token_transfer_context(&env)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::UnknownSigner
    );
}

#[test]
fn wrong_signature_order_fails() {
    let env = Env::default();
    let account = setup(&env, 3, 2);
    let payload = BytesN::random(&env);
    // Reversed order: keys are sorted ascending, so [1, 0] violates it.
    let signatures = vec![&env, sign(&env, 1, &payload), sign(&env, 0, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            signatures.into_val(&env),
            &vec![&env, token_transfer_context(&env)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::BadSignatureOrder
    );
}

#[test]
fn duplicate_signature_fails() {
    let env = Env::default();
    let account = setup(&env, 3, 2);
    let payload = BytesN::random(&env);
    let signatures = vec![&env, sign(&env, 0, &payload), sign(&env, 0, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            signatures.into_val(&env),
            &vec![&env, token_transfer_context(&env)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::BadSignatureOrder
    );
}

#[test]
fn self_admin_needs_all_signers() {
    let env = Env::default();
    let account = setup(&env, 3, 2);
    let payload = BytesN::random(&env);

    // Threshold (2 of 3) is NOT enough for the account's own functions.
    let two = vec![&env, sign(&env, 0, &payload), sign(&env, 1, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            two.into_val(&env),
            &vec![&env, self_admin_context(&env, &account)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::NotEnoughSigners
    );

    // All three signers pass.
    let all = vec![
        &env,
        sign(&env, 0, &payload),
        sign(&env, 1, &payload),
        sign(&env, 2, &payload),
    ];
    env.try_invoke_contract_check_auth::<AccError>(
        &account,
        &payload,
        all.into_val(&env),
        &vec![&env, self_admin_context(&env, &account)],
    )
    .unwrap();
}

#[test]
#[should_panic(expected = "Error(Contract, #4)")]
fn zero_threshold_rejected() {
    let env = Env::default();
    setup(&env, 2, 0);
}

#[test]
#[should_panic(expected = "Error(Contract, #4)")]
fn threshold_above_signer_count_rejected() {
    let env = Env::default();
    setup(&env, 2, 3);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn duplicate_signer_in_constructor_rejected() {
    let env = Env::default();
    let keys = generate_keys(&env, 1);
    let dup = vec![&env, keys.get(0).unwrap(), keys.get(0).unwrap()];
    env.register(MultisigContract, (dup, 1u32));
}

#[test]
fn max_signers_constructor_accepted() {
    let env = Env::default();
    let account = setup(&env, MAX_SIGNERS as usize, 1);
    let client = MultisigContractClient::new(&env, &account);
    assert_eq!(client.threshold(), 1);
}

#[test]
#[should_panic(expected = "Error(Contract, #6)")]
fn too_many_signers_in_constructor_rejected() {
    let env = Env::default();
    setup(&env, MAX_SIGNERS as usize + 1, 1);
}

#[test]
fn max_signers_rotate_accepted() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 2, 1);
    let client = MultisigContractClient::new(&env, &account);

    let new_signers = generate_keys(&env, MAX_SIGNERS as usize);
    client.rotate_signers(&new_signers, &1);
    assert_eq!(client.threshold(), 1);
}

#[test]
fn too_many_signers_rotate_rejected() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 2, 1);
    let client = MultisigContractClient::new(&env, &account);

    let new_signers = generate_keys(&env, MAX_SIGNERS as usize + 1);
    assert_eq!(
        client.try_rotate_signers(&new_signers, &1),
        Err(contract_err(AccError::TooManySigners))
    );
    assert_eq!(client.threshold(), 1);
}

#[test]
fn threshold_getter_works() {
    let env = Env::default();
    let account = setup(&env, 3, 2);
    let client = MultisigContractClient::new(&env, &account);
    assert_eq!(client.threshold(), 2);
}

#[test]
fn rotate_signers_replaces_signers_and_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 3, 2);
    let client = MultisigContractClient::new(&env, &account);

    let new_signers = generate_keys(&env, 2);
    client.rotate_signers(&new_signers, &1);
    // Events cover only the latest top-level call, so count them now.
    let published = env.events().all().filter_by_contract(&client.address).events().len();
    assert_eq!(client.threshold(), 1);
    assert_eq!(published, 1);
}

#[test]
fn set_threshold_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 3, 1);
    let client = MultisigContractClient::new(&env, &account);

    client.set_threshold(&2);
    // Events cover only the latest top-level call, so count them now.
    let published = env.events().all().filter_by_contract(&client.address).events().len();
    assert_eq!(client.threshold(), 2);
    assert_eq!(published, 1);
}

#[test]
fn set_threshold_enforces_new_threshold_and_rejects_invalid_values() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 3, 1);
    let client = MultisigContractClient::new(&env, &account);

    assert_eq!(
        client.try_set_threshold(&0),
        Err(contract_err(AccError::InvalidThreshold))
    );
    assert_eq!(
        client.try_set_threshold(&4),
        Err(contract_err(AccError::InvalidThreshold))
    );
    assert_eq!(client.threshold(), 1);

    client.set_threshold(&2);
    assert_eq!(client.threshold(), 2);

    let payload = BytesN::random(&env);
    let one = vec![&env, sign(&env, 0, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            one.into_val(&env),
            &vec![&env, token_transfer_context(&env)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::NotEnoughSigners
    );

    let two = vec![&env, sign(&env, 0, &payload), sign(&env, 1, &payload)];
    env.try_invoke_contract_check_auth::<AccError>(
        &account,
        &payload,
        two.into_val(&env),
        &vec![&env, token_transfer_context(&env)],
    )
    .unwrap();
}

#[test]
fn set_admin_threshold_enforces_new_threshold_and_rejects_invalid_values() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 3, 1);
    let client = MultisigContractClient::new(&env, &account);

    assert_eq!(client.admin_threshold(), 3);
    assert_eq!(
        client.try_set_admin_threshold(&0),
        Err(contract_err(AccError::InvalidThreshold))
    );
    assert_eq!(
        client.try_set_admin_threshold(&4),
        Err(contract_err(AccError::InvalidThreshold))
    );
    assert_eq!(client.admin_threshold(), 3);

    client.set_admin_threshold(&2);
    assert_eq!(client.admin_threshold(), 2);

    let payload = BytesN::random(&env);
    let one = vec![&env, sign(&env, 0, &payload)];
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            one.into_val(&env),
            &vec![&env, self_admin_context(&env, &account)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::NotEnoughSigners
    );

    let two = vec![&env, sign(&env, 0, &payload), sign(&env, 1, &payload)];
    env.try_invoke_contract_check_auth::<AccError>(
        &account,
        &payload,
        two.into_val(&env),
        &vec![&env, self_admin_context(&env, &account)],
    )
    .unwrap();
}

#[test]
fn rotate_signers_rejects_invalid_inputs_and_invalidates_old_signers() {
    let env = Env::default();
    env.mock_all_auths();
    let account = setup(&env, 3, 2);
    let client = MultisigContractClient::new(&env, &account);

    let payload = BytesN::random(&env);
    let old_sig = sign(&env, 0, &payload);

    let new_signers = generate_keys(&env, 2);
    assert_eq!(
        client.try_rotate_signers(&new_signers, &0),
        Err(contract_err(AccError::InvalidThreshold))
    );
    assert_eq!(
        client.try_rotate_signers(&new_signers, &3),
        Err(contract_err(AccError::InvalidThreshold))
    );

    let dup_signers = vec![
        &env,
        new_signers.get(0).unwrap(),
        new_signers.get(0).unwrap(),
    ];
    assert_eq!(
        client.try_rotate_signers(&dup_signers, &1),
        Err(contract_err(AccError::DuplicateSigner))
    );

    client.rotate_signers(&new_signers, &1);
    assert_eq!(client.threshold(), 1);

    // A signature from the replaced signer set is now rejected as UnknownSigner.
    assert_eq!(
        env.try_invoke_contract_check_auth::<AccError>(
            &account,
            &payload,
            vec![&env, old_sig].into_val(&env),
            &vec![&env, token_transfer_context(&env)],
        )
        .err()
        .unwrap()
        .unwrap(),
        AccError::UnknownSigner
    );

    // A signature from the new signer set passes.
    env.try_invoke_contract_check_auth::<AccError>(
        &account,
        &payload,
        vec![&env, sign(&env, 0, &payload)].into_val(&env),
        &vec![&env, token_transfer_context(&env)],
    )
    .unwrap();
}

#[test]
fn instance_ttl_survives_default_ttl_expiry() {
    const DEFAULT_ENTRY_TTL: u32 = 4_096;

    let env = Env::default();
    let account = setup(&env, 3, 2);
    let client = MultisigContractClient::new(&env, &account);

    let ttl = env.as_contract(&account, || env.storage().instance().get_ttl());
    assert!(ttl > DEFAULT_ENTRY_TTL);

    env.ledger()
        .with_mut(|li| li.sequence_number += DEFAULT_ENTRY_TTL + 1);

    assert_eq!(client.threshold(), 2);

    let payload = BytesN::random(&env);
    let signatures = vec![
        &env,
        sign(&env, 0, &payload),
        sign(&env, 1, &payload),
        sign(&env, 2, &payload),
    ];
    env.try_invoke_contract_check_auth::<AccError>(
        &account,
        &payload,
        signatures.into_val(&env),
        &vec![&env, token_transfer_context(&env)],
    )
    .unwrap();

    env.mock_all_auths();
    let new_signers = generate_keys(&env, 2);
    client.rotate_signers(&new_signers, &1);
    assert_eq!(client.threshold(), 1);
    assert!(env.as_contract(&account, || env.storage().instance().get_ttl()) > DEFAULT_ENTRY_TTL);
}
