use super::*;
use soroban_sdk::testutils::{Address as _, Events as _};
use soroban_sdk::xdr::{ScErrorCode, ScErrorType};
use soroban_sdk::{symbol_short, Address, Env, Error, Event};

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

#[test]
fn test_authorized_action() {
    let env = Env::default();
    env.mock_all_auths();

    let contract = env.register(Receiver, ());
    let client = ReceiverClient::new(&env, &contract);

    let caller = Address::generate(&env);
    let message = symbol_short!("test");

    let result = client.authorized_action(&caller, &message);

    assert_eq!(result, message);
}

#[test]
fn test_authorized_action_rejects_missing_auth() {
    let env = Env::default();
    let contract = env.register(Receiver, ());
    let client = ReceiverClient::new(&env, &contract);
    let caller = Address::generate(&env);

    let result = client.try_authorized_action(&caller, &symbol_short!("test"));

    assert_eq!(
        result,
        Err(Ok(Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction,
        )))
    );
}

#[test]
fn test_authorized_action_publishes_event() {
    let env = Env::default();
    env.mock_all_auths();

    let contract = env.register(Receiver, ());
    let client = ReceiverClient::new(&env, &contract);

    let caller = Address::generate(&env);
    let message = symbol_short!("test");
    client.authorized_action(&caller, &message);

    assert_eq!(all_events(&env).len(), 1);
    let expected = ActionPerformed { caller, message };
    assert_eq!(env.events().all(), [expected.to_xdr(&env, &contract)]);
}
