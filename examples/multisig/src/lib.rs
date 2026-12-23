//! An M-of-N multisig account contract.
//!
//! Based on the official custom-account example in stellar/soroban-examples.
//! The contract stores a set of ed25519 signer public keys and a threshold
//! `M`. Any `require_auth` for this contract's address passes when at least
//! `M` valid, correctly ordered signatures over the signature payload are
//! provided. Operations on the account contract itself (such as
//! `set_threshold` or `rotate_signers`) require at least an admin threshold
//! `A` of signatures, which defaults to *every* signer and can be lowered with
//! `set_admin_threshold`.
#![no_std]

use soroban_sdk::{
    auth::{Context, CustomAccountInterface},
    contract, contracterror, contractimpl, contracttype,
    crypto::Hash,
    symbol_short, BytesN, Env, Vec,
};

pub const DAY_IN_LEDGERS: u32 = 17_280;
pub const INSTANCE_TTL_EXTEND_TO: u32 = 30 * DAY_IN_LEDGERS;
pub const INSTANCE_TTL_THRESHOLD: u32 = INSTANCE_TTL_EXTEND_TO - DAY_IN_LEDGERS;

/// Maximum number of signers the account can hold.
///
/// The signer set is stored in instance storage, which has a size limit, and
/// `__check_auth` cost grows with every signer. Bounding the count keeps both
/// the stored state and the authentication cost predictable.
pub const MAX_SIGNERS: u32 = 32;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum AccError {
    NotEnoughSigners = 1,
    UnknownSigner = 2,
    BadSignatureOrder = 3,
    InvalidThreshold = 4,
    DuplicateSigner = 5,
    TooManySigners = 6,
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    /// Number of configured signers (`N`).
    SignerCnt,
    /// Current signer public keys.
    Signers,
    /// Required number of signatures (`M`).
    Threshold,
    /// Explicit signatures required for operations on the account itself
    /// (`A`). Absent means every signer is required.
    AdminThreshold,
    /// Marker entry per signer public key.
    Signer(BytesN<32>),
}

/// One signature over the signature payload, paired with the signing key.
#[contracttype]
#[derive(Clone)]
pub struct AccSignature {
    pub public_key: BytesN<32>,
    pub signature: BytesN<64>,
}

#[contract]
pub struct MultisigContract;

#[contractimpl]
impl MultisigContract {
    /// Initialize the account with ed25519 public keys and a threshold.
    ///
    /// A constructor makes creation and initialization atomic, so nobody can
    /// front-run the setup with their own keys.
    ///
    /// The signer set may contain at most [`MAX_SIGNERS`] keys; a larger set
    /// panics with [`AccError::TooManySigners`].
    pub fn __constructor(env: Env, signers: Vec<BytesN<32>>, threshold: u32) {
        if signers.len() > MAX_SIGNERS {
            panic_with_error(&env, AccError::TooManySigners);
        }
        if threshold == 0 || threshold > signers.len() {
            panic_with_error(&env, AccError::InvalidThreshold);
        }
        for signer in signers.iter() {
            if env
                .storage()
                .instance()
                .has(&DataKey::Signer(signer.clone()))
            {
                panic_with_error(&env, AccError::DuplicateSigner);
            }
            env.storage().instance().set(&DataKey::Signer(signer), &());
        }
        env.storage().instance().set(&DataKey::Signers, &signers);
        env.storage()
            .instance()
            .set(&DataKey::SignerCnt, &signers.len());
        env.storage()
            .instance()
            .set(&DataKey::Threshold, &threshold);
        extend_instance_ttl(&env);
    }

    /// Atomically replace the signer set and threshold.
    ///
    /// Requires authorization from the contract itself (the admin threshold
    /// of current signers).
    ///
    /// The new signer set may contain at most [`MAX_SIGNERS`] keys; a larger
    /// set panics with [`AccError::TooManySigners`].
    pub fn rotate_signers(env: Env, new_signers: Vec<BytesN<32>>, new_threshold: u32) {
        env.current_contract_address().require_auth();
        if new_signers.len() > MAX_SIGNERS {
            panic_with_error(&env, AccError::TooManySigners);
        }
        if new_threshold == 0 || new_threshold > new_signers.len() {
            panic_with_error(&env, AccError::InvalidThreshold);
        }

        // An explicit admin threshold that no longer fits the new signer set
        // is dropped, falling back to the default of every signer.
        if let Some(admin_threshold) = env
            .storage()
            .instance()
            .get::<_, u32>(&DataKey::AdminThreshold)
        {
            if admin_threshold > new_signers.len() {
                env.storage().instance().remove(&DataKey::AdminThreshold);
            }
        }

        if let Some(old_signers) = env
            .storage()
            .instance()
            .get::<_, Vec<BytesN<32>>>(&DataKey::Signers)
        {
            for signer in old_signers.iter() {
                env.storage().instance().remove(&DataKey::Signer(signer));
            }
        }

        for signer in new_signers.iter() {
            if env
                .storage()
                .instance()
                .has(&DataKey::Signer(signer.clone()))
            {
                panic_with_error(&env, AccError::DuplicateSigner);
            }
            env.storage().instance().set(&DataKey::Signer(signer), &());
        }

        env.storage()
            .instance()
            .set(&DataKey::Signers, &new_signers);
        env.storage()
            .instance()
            .set(&DataKey::SignerCnt, &new_signers.len());
        env.storage()
            .instance()
            .set(&DataKey::Threshold, &new_threshold);
        extend_instance_ttl(&env);

        env.events().publish(
            (symbol_short!("rotate"), env.current_contract_address()),
            (new_signers.len(), new_threshold),
        );
    }

    /// Change the signature threshold.
    ///
    /// `require_auth` on the contract's own address routes back through
    /// `__check_auth`, which demands the admin threshold of signatures for
    /// operations on the account itself — no duplicate auth logic needed.
    pub fn set_threshold(env: Env, threshold: u32) {
        env.current_contract_address().require_auth();
        let signer_cnt: u32 = env.storage().instance().get(&DataKey::SignerCnt).unwrap();
        if threshold == 0 || threshold > signer_cnt {
            panic_with_error(&env, AccError::InvalidThreshold);
        }
        env.storage()
            .instance()
            .set(&DataKey::Threshold, &threshold);
        extend_instance_ttl(&env);

        env.events().publish(
            (symbol_short!("thresh"), env.current_contract_address()),
            threshold,
        );
    }

    /// Change the admin threshold (`A`): how many signatures operations on the
    /// account itself (`rotate_signers`, `set_threshold`, this function) need.
    ///
    /// Lowering it lets a smaller group change the account's keys, so a lost
    /// key cannot block rotation, but any `A` signers can take over the account.
    pub fn set_admin_threshold(env: Env, admin_threshold: u32) {
        env.current_contract_address().require_auth();
        let signer_cnt: u32 = env.storage().instance().get(&DataKey::SignerCnt).unwrap();
        if admin_threshold == 0 || admin_threshold > signer_cnt {
            panic_with_error(&env, AccError::InvalidThreshold);
        }
        env.storage()
            .instance()
            .set(&DataKey::AdminThreshold, &admin_threshold);
        extend_instance_ttl(&env);

        env.events().publish(
            (symbol_short!("admin"), env.current_contract_address()),
            admin_threshold,
        );
    }

    /// Current threshold (`M`).
    pub fn threshold(env: Env) -> u32 {
        env.storage().instance().get(&DataKey::Threshold).unwrap()
    }

    /// Current admin threshold (`A`). Defaults to every signer.
    pub fn admin_threshold(env: Env) -> u32 {
        read_admin_threshold(&env)
    }

    /// Current signer public keys (`N`), in the order they were set.
    pub fn signers(env: Env) -> Vec<BytesN<32>> {
        env.storage().instance().get(&DataKey::Signers).unwrap()
    }
}

#[contractimpl]
impl CustomAccountInterface for MultisigContract {
    type Signature = Vec<AccSignature>;
    type Error = AccError;

    /// Called by the Soroban host for every `require_auth` on this
    /// contract's address. Never callable directly.
    #[allow(non_snake_case)]
    fn __check_auth(
        env: Env,
        signature_payload: Hash<32>,
        signatures: Vec<AccSignature>,
        auth_contexts: Vec<Context>,
    ) -> Result<(), AccError> {
        // 1. Authentication: every provided signature must be valid, from a
        //    known signer, in strictly ascending key order (cheap dedup).
        authenticate(&env, &signature_payload, &signatures)?;

        let signer_cnt: u32 = env.storage().instance().get(&DataKey::SignerCnt).unwrap();
        let threshold: u32 = env.storage().instance().get(&DataKey::Threshold).unwrap();
        let all_signed = signatures.len() == signer_cnt;

        // 2. Authorization policy.
        let curr_contract = env.current_contract_address();
        let mut required = threshold;
        for context in auth_contexts.iter() {
            match &context {
                // Operations on the account contract itself need the admin threshold.
                Context::Contract(c) if c.contract == curr_contract => {
                    required = required.max(read_admin_threshold(&env));
                }
                Context::Contract(_) => {}
                // Deploying new contracts on the account's behalf needs every signer.
                Context::CreateContractHostFn(_) | Context::CreateContractWithCtorHostFn(_) => {
                    if !all_signed {
                        return Err(AccError::NotEnoughSigners);
                    }
                }
            }
        }
        if signatures.len() < required {
            return Err(AccError::NotEnoughSigners);
        }
        Ok(())
    }
}

fn authenticate(
    env: &Env,
    signature_payload: &Hash<32>,
    signatures: &Vec<AccSignature>,
) -> Result<(), AccError> {
    for i in 0..signatures.len() {
        let signature = signatures.get_unchecked(i);
        if i > 0 {
            let prev = signatures.get_unchecked(i - 1);
            if prev.public_key >= signature.public_key {
                return Err(AccError::BadSignatureOrder);
            }
        }
        if !env
            .storage()
            .instance()
            .has(&DataKey::Signer(signature.public_key.clone()))
        {
            return Err(AccError::UnknownSigner);
        }
        env.crypto().ed25519_verify(
            &signature.public_key,
            &signature_payload.clone().into(),
            &signature.signature,
        );
    }
    Ok(())
}

fn read_admin_threshold(env: &Env) -> u32 {
    match env.storage().instance().get(&DataKey::AdminThreshold) {
        Some(admin_threshold) => admin_threshold,
        None => env.storage().instance().get(&DataKey::SignerCnt).unwrap(),
    }
}

fn extend_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL_EXTEND_TO);
}

fn panic_with_error(env: &Env, err: AccError) -> ! {
    soroban_sdk::panic_with_error!(env, err)
}

#[cfg(test)]
mod test;
