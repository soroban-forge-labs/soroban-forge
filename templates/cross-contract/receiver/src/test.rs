use super::*;
use soroban_sdk::testutils::{Address as _, Events as _};
use soroban_sdk::{symbol_short, Address, Env, Event};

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
fn test_authorized_action_publishes_event() {
    let env = Env::default();
    env.mock_all_auths();

    let contract = env.register(Receiver, ());
    let client = ReceiverClient::new(&env, &contract);

    let caller = Address::generate(&env);
    let message = symbol_short!("test");
    client.authorized_action(&caller, &message);

    assert_eq!(env.events().all().len(), 1);
    let expected = ActionPerformed { caller, message };
    assert_eq!(env.events().all(), [expected.to_xdr(&env, &contract)]);
}
