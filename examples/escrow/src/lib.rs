#![no_std]

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, panic_with_error, symbol_short, token,
    Address, Env,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    AlreadyInitialized = 1,
    AmountMustBePositive = 2,
    TimeoutMustBeAFutureAbsoluteLedgerSequence = 3,
    DepositCanOnlyBeMadeInPendingState = 4,
    FundsNotDepositedYet = 5,
    FundsNotDepositedOrAlreadySettled = 6,
    TimeoutHasNotBeenReachedYet = 7,
}

const LEDGERS_PER_DAY: u32 = 17_280;
const INSTANCE_TTL_THRESHOLD: u32 = 30 * LEDGERS_PER_DAY;
const INSTANCE_TTL_EXTEND_TO: u32 = 60 * LEDGERS_PER_DAY;

fn extend_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL_EXTEND_TO);
}

/// State of the escrow.
#[contracttype]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum EscrowState {
    /// Awaiting deposit.
    Pending,
    /// Funds have been deposited and are held.
    Funded,
    /// Funds were released to the recipient.
    Released,
    /// Funds were refunded to the depositor.
    Refunded,
}

#[contracttype]
pub enum DataKey {
    Depositor,
    Recipient,
    Approver,
    TokenId,
    Amount,
    Timeout,
    State,
}

#[contract]
pub struct EscrowContract;

#[contractimpl]
impl EscrowContract {
    /// Initialize the escrow.
    ///
    /// * `depositor`  — address that will deposit the funds
    /// * `recipient`  — address that receives funds on successful release
    /// * `approver`   — address authorized to call `approve_release`
    /// * `token_id`   — contract address of the SEP-41 token held in escrow
    /// * `amount`     — token amount to be escrowed
    /// * `timeout`    — absolute ledger sequence after which the depositor may
    ///                  claim a refund via `refund_on_timeout`
    pub fn __constructor(
        env: Env,
        depositor: Address,
        recipient: Address,
        approver: Address,
        token_id: Address,
        amount: i128,
        timeout: u32,
    ) {
        if amount <= 0 {
            panic_with_error!(&env, Error::AmountMustBePositive);
        }
        if timeout <= env.ledger().sequence() {
            panic_with_error!(&env, Error::TimeoutMustBeAFutureAbsoluteLedgerSequence);
        }
        env.storage()
            .instance()
            .set(&DataKey::Depositor, &depositor);
        env.storage()
            .instance()
            .set(&DataKey::Recipient, &recipient);
        env.storage().instance().set(&DataKey::Approver, &approver);
        env.storage().instance().set(&DataKey::TokenId, &token_id);
        env.storage().instance().set(&DataKey::Amount, &amount);
        env.storage().instance().set(&DataKey::Timeout, &timeout);
        env.storage()
            .instance()
            .set(&DataKey::State, &EscrowState::Pending);
        extend_instance_ttl(&env);
    }

    /// Deposit the escrowed amount into this contract.
    ///
    /// Must be called by the depositor after `initialize`.
    pub fn deposit(env: Env) {
        extend_instance_ttl(&env);
        let state: EscrowState = env
            .storage()
            .instance()
            .get(&DataKey::State)
            .expect("escrow not initialized");
        if state != EscrowState::Pending {
            panic_with_error!(&env, Error::DepositCanOnlyBeMadeInPendingState);
        }

        let depositor: Address = env.storage().instance().get(&DataKey::Depositor).unwrap();
        depositor.require_auth();

        let token_id: Address = env.storage().instance().get(&DataKey::TokenId).unwrap();
        let amount: i128 = env.storage().instance().get(&DataKey::Amount).unwrap();

        let token = token::Client::new(&env, &token_id);
        token.transfer(&depositor, &env.current_contract_address(), &amount);

        env.storage()
            .instance()
            .set(&DataKey::State, &EscrowState::Funded);

        env.events()
            .publish((symbol_short!("deposit"), depositor), amount);
    }

    /// Release funds to the recipient.
    ///
    /// Must be called by the approver while the escrow is in `Funded` state.
    pub fn approve_release(env: Env) {
        extend_instance_ttl(&env);
        let state: EscrowState = env
            .storage()
            .instance()
            .get(&DataKey::State)
            .expect("escrow not initialized");
        if state != EscrowState::Funded {
            panic_with_error!(&env, Error::FundsNotDepositedYet);
        }

        let approver: Address = env.storage().instance().get(&DataKey::Approver).unwrap();
        approver.require_auth();

        let token_id: Address = env.storage().instance().get(&DataKey::TokenId).unwrap();
        let amount: i128 = env.storage().instance().get(&DataKey::Amount).unwrap();
        let recipient: Address = env.storage().instance().get(&DataKey::Recipient).unwrap();

        let token = token::Client::new(&env, &token_id);
        token.transfer(&env.current_contract_address(), &recipient, &amount);

        env.storage()
            .instance()
            .set(&DataKey::State, &EscrowState::Released);

        env.events()
            .publish((symbol_short!("release"), recipient), amount);
    }

    /// Refund the depositor after the timeout has passed.
    ///
    /// Anyone may call this, but the funds always go back to the depositor.
    pub fn refund_on_timeout(env: Env) {
        extend_instance_ttl(&env);
        let state: EscrowState = env
            .storage()
            .instance()
            .get(&DataKey::State)
            .expect("escrow not initialized");
        if state != EscrowState::Funded {
            panic_with_error!(&env, Error::FundsNotDepositedOrAlreadySettled);
        }

        let timeout: u32 = env.storage().instance().get(&DataKey::Timeout).unwrap();
        if env.ledger().sequence() <= timeout {
            panic_with_error!(&env, Error::TimeoutHasNotBeenReachedYet);
        }

        let token_id: Address = env.storage().instance().get(&DataKey::TokenId).unwrap();
        let amount: i128 = env.storage().instance().get(&DataKey::Amount).unwrap();
        let depositor: Address = env.storage().instance().get(&DataKey::Depositor).unwrap();

        let token = token::Client::new(&env, &token_id);
        token.transfer(&env.current_contract_address(), &depositor, &amount);

        env.storage()
            .instance()
            .set(&DataKey::State, &EscrowState::Refunded);

        env.events()
            .publish((symbol_short!("refund"), depositor), amount);
    }

    /// Return the current escrow state.
    pub fn get_state(env: Env) -> EscrowState {
        extend_instance_ttl(&env);
        env.storage()
            .instance()
            .get(&DataKey::State)
            .expect("escrow not initialized")
    }
}

#[cfg(test)]
mod test;
