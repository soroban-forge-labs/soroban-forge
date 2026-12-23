#![cfg(test)]

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    Address, Env, IntoVal,
};

// Tests use the built-in Stellar Asset Contract as the SEP-41 token.
mod token_contract {
    pub use soroban_sdk::token::TokenClient as Client;
}

/// Helper: set up a token, mint `amount` to `depositor`, and wire up escrow.
fn setup(
    env: &Env,
    depositor: &Address,
    recipient: &Address,
    approver: &Address,
    amount: i128,
    timeout: u32,
) -> (EscrowContractClient<'static>, Address) {
    env.mock_all_auths();

    let token_admin = Address::generate(env);
    let token_id = env
        .register_stellar_asset_contract_v2(token_admin.clone())
        .address();
    soroban_sdk::token::StellarAssetClient::new(env, &token_id).mint(depositor, &amount);

    let escrow_id = env.register(
        EscrowContract,
        (
            depositor.clone(),
            recipient.clone(),
            approver.clone(),
            token_id.clone(),
            amount,
            timeout,
        ),
    );
    let escrow = EscrowContractClient::new(env, &escrow_id);
    (escrow, token_id)
}

#[test]
fn deposit_and_release() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let recipient = Address::generate(&env);
    let approver = Address::generate(&env);

    let (escrow, token_id) = setup(&env, &depositor, &recipient, &approver, 500, 1000);
    escrow.deposit();
    assert_eq!(env.auths()[0].0, depositor);
    assert_eq!(escrow.get_state(), EscrowState::Funded);

    escrow.approve_release();
    assert_eq!(env.auths()[0].0, approver);
    assert_eq!(escrow.get_state(), EscrowState::Released);

    let token = token_contract::Client::new(&env, &token_id);
    assert_eq!(token.balance(&recipient), 500);

    assert_eq!(
        escrow.try_approve_release(),
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::FundsNotDepositedYet as u32
        )))
    );
}

#[test]
fn non_approver_cannot_approve_release() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let recipient = Address::generate(&env);
    let approver = Address::generate(&env);
    let (escrow, _) = setup(&env, &depositor, &recipient, &approver, 100, 1000);
    escrow.deposit();

    env.mock_auths(&[]);
    let stranger = Address::generate(&env);
    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &escrow.address,
            fn_name: "approve_release",
            args: ().into_val(&env),
            sub_invokes: &[],
        },
    }]);

    // The approver's require_auth rejects this as an authorization failure.
    let result = escrow.try_approve_release();
    assert!(result.is_err(), "unexpected approval result: {result:?}");
}

#[test]
fn wrong_depositor_cannot_deposit() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let recipient = Address::generate(&env);
    let approver = Address::generate(&env);
    let (escrow, _) = setup(&env, &depositor, &recipient, &approver, 100, 1000);
    let stranger = Address::generate(&env);
    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &escrow.address,
            fn_name: "deposit",
            args: ().into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(escrow.try_deposit().is_err());
}

#[test]
fn refund_after_timeout() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let recipient = Address::generate(&env);
    let approver = Address::generate(&env);

    let (escrow, token_id) = setup(&env, &depositor, &recipient, &approver, 300, 100);
    escrow.deposit();

    env.ledger().with_mut(|li| li.sequence_number = 101);
    escrow.refund_on_timeout();
    assert_eq!(escrow.get_state(), EscrowState::Refunded);

    let token = token_contract::Client::new(&env, &token_id);
    assert_eq!(token.balance(&depositor), 300);
}

#[test]
fn refund_before_timeout_fails() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let recipient = Address::generate(&env);
    let approver = Address::generate(&env);

    let (escrow, _) = setup(&env, &depositor, &recipient, &approver, 100, 1000);
    escrow.deposit();
    assert_eq!(
        escrow.try_refund_on_timeout(),
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::TimeoutHasNotBeenReachedYet as u32
        )))
    );
}
