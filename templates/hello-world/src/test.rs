use super::*;
use soroban_sdk::{vec, Env, String};

#[test]
fn hello_greets() {
    let env = Env::default();
    let contract_id = env.register(HelloContract, ());
    let client = HelloContractClient::new(&env, &contract_id);

    let words = client.hello(&String::from_str(&env, "Forge")); // minor formatting
    assert_eq!(
        words,
        vec![
            &env,
            String::from_str(&env, "Hello"),
            String::from_str(&env, "Forge"),
        ]
    );
}

#[test]
fn hello_rejects_empty_recipient() {
    let env = Env::default();
    let contract_id = env.register(HelloContract, ());
    let client = HelloContractClient::new(&env, &contract_id);

    let result = client.try_hello(&String::from_str(&env, ""));

    assert_eq!(
        result,
        Err(Ok(soroban_sdk::Error::from_contract_error(
            HelloError::EmptyRecipient as u32
        )))
    );
}
