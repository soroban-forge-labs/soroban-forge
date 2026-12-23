#![no_std]

use soroban_sdk::{contract, contracterror, contractimpl, panic_with_error, vec, Env, String, Vec};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum HelloError {
    EmptyRecipient = 1,
}

#[contract]
pub struct HelloContract;

#[contractimpl]
impl HelloContract {
    /// Returns a greeting for `to`.
    pub fn hello(env: Env, to: String) -> Vec<String> {
        if to.is_empty() {
            panic_with_error!(&env, HelloError::EmptyRecipient);
        }
        vec![&env, String::from_str(&env, "Hello"), to] // simple greeting
    }
}

#[cfg(test)]
mod test;
