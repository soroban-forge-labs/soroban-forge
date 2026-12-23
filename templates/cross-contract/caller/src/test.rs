use super::*;
use receiver::{ActionPerformed, Receiver};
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

/// Test setup: registers both caller and receiver contracts
fn setup(env: &Env) -> (Address, Address) {
    // The receiver calls `require_auth()` below the root invocation, so the
    // mock has to allow non-root authorization.
    env.mock_all_auths_allowing_non_root_auth();

    // Register the receiver contract
    let receiver_contract = env.register(Receiver, ());

    // Register the caller contract
    let caller_contract = env.register(Caller, ());

    (caller_contract, receiver_contract)
}

#[test]
fn test_cross_contract_call_with_auth() {
    let env = Env::default();
    let (caller_contract, receiver_contract) = setup(&env);

    let caller = CallerClient::new(&env, &caller_contract);
    let authorized_user = Address::generate(&env);
    let message = symbol_short!("hello");

    // Invoke caller which will call receiver
    // Both authorization requirements are satisfied by the test environment
    let result = caller.invoke_receiver(&receiver_contract, &authorized_user, &message);

    // Verify the call succeeded and returned the message
    assert_eq!(result, message);
}

#[test]
fn test_cross_contract_call_rejects_missing_auth() {
    let env = Env::default();
    let receiver_contract = env.register(Receiver, ());
    let caller_contract = env.register(Caller, ());
    let caller = CallerClient::new(&env, &caller_contract);
    let target_user = Address::generate(&env);

    let result = caller.try_invoke_receiver(
        &receiver_contract,
        &target_user,
        &symbol_short!("test"),
    );

    assert_eq!(
        result,
        Err(Ok(Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction,
        )))
    );
}

#[test]
fn test_cross_contract_call_multiple_invocations() {
    let env = Env::default();
    let (caller_contract, receiver_contract) = setup(&env);

    let caller = CallerClient::new(&env, &caller_contract);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    // Make multiple calls with different users and messages
    let msg1 = symbol_short!("first");
    let result1 = caller.invoke_receiver(&receiver_contract, &alice, &msg1);
    assert_eq!(result1, msg1);

    let msg2 = symbol_short!("second");
    let result2 = caller.invoke_receiver(&receiver_contract, &bob, &msg2);
    assert_eq!(result2, msg2);

    // Different message for same user
    let msg3 = symbol_short!("third");
    let result3 = caller.invoke_receiver(&receiver_contract, &alice, &msg3);
    assert_eq!(result3, msg3);
}

#[test]
fn test_end_to_end_cross_contract_auth() {
    // This test demonstrates the complete flow:
    // 1. A user authorizes a transaction
    // 2. The caller contract processes it
    // 3. The caller invokes the receiver contract
    // 4. The receiver checks authorization (which propagates from step 1)
    // 5. Both contracts succeed

    let env = Env::default();
    env.mock_all_auths_allowing_non_root_auth();

    let receiver = env.register(Receiver, ());
    let caller = env.register(Caller, ());

    let caller_client = CallerClient::new(&env, &caller);
    let user = Address::generate(&env);

    // The key insight: even though the receiver contract calls require_auth(),
    // the authorization is satisfied by the original transaction's auth_entries,
    // which the test environment automatically handles.
    let message = symbol_short!("authed");
    let result = caller_client.invoke_receiver(&receiver, &user, &message);

    assert_eq!(result, message);
}

#[test]
fn test_cross_contract_call_publishes_both_events() {
    let env = Env::default();
    let (caller_contract, receiver_contract) = setup(&env);

    let caller = CallerClient::new(&env, &caller_contract);
    let user = Address::generate(&env);
    let message = symbol_short!("hello");
    caller.invoke_receiver(&receiver_contract, &user, &message);

    // The receiver publishes first, then the caller once the call returns.
    assert_eq!(all_events(&env).len(), 2);
    let received = ActionPerformed {
        caller: user.clone(),
        message: message.clone(),
    };
    let invoked = InvokedReceiver {
        target_user: user,
        message,
    };
    assert_eq!(
        env.events().all(),
        [
            received.to_xdr(&env, &receiver_contract),
            invoked.to_xdr(&env, &caller_contract),
        ]
    );
}
