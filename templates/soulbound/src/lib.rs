//! A soulbound (non-transferable) token contract: admin-gated minting,
//! self-service burning by the holder, admin revocation, and a `transfer`
//! entrypoint that is always rejected — tokens are permanently bound to the
//! address they were minted to.

#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, panic_with_error, Address, Env, String,
};

/// Ledgers per day, assuming ~5s per ledger.
pub const DAY_IN_LEDGERS: u32 = 17280;
/// Persistent data TTL (30 days).
pub const PERSISTENT_TTL: u32 = 30 * DAY_IN_LEDGERS;
/// Threshold to trigger TTL extension.
pub const PERSISTENT_TTL_THRESHOLD: u32 = PERSISTENT_TTL - DAY_IN_LEDGERS;
/// Instance storage TTL (30 days): admin and collection metadata are bumped on
/// every state-changing call so the contract is not archived while in use.
pub const INSTANCE_TTL: u32 = 30 * DAY_IN_LEDGERS;
/// Threshold to trigger instance TTL extension.
pub const INSTANCE_TTL_THRESHOLD: u32 = INSTANCE_TTL - DAY_IN_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    NotAuthorized = 1,
    TokenNotFound = 2,
    TokenAlreadyExists = 3,
    NonTransferable = 4,
    /// `accept_admin` or `cancel_admin_proposal` called with no proposal pending.
    NoPendingAdmin = 5,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    PendingAdmin,
    Name,
    Symbol,
    Owner(u32),
    Balance(Address),
    Uri(u32),
}

fn extend_persistent_ttl(env: &Env, key: &DataKey) {
    env.storage()
        .persistent()
        .extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL);
}

fn extend_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL);
}

/// Delete `token_id` (currently owned by `owner`) and decrement `owner`'s balance.
fn remove_token(env: &Env, token_id: u32, owner: &Address) {
    let owner_key = DataKey::Owner(token_id);
    env.storage().persistent().remove(&owner_key);

    let uri_key = DataKey::Uri(token_id);
    env.storage().persistent().remove(&uri_key);

    let balance_key = DataKey::Balance(owner.clone());
    let balance = SoulboundContract::balance_of(env.clone(), owner.clone());
    if balance > 0 {
        env.storage()
            .persistent()
            .set(&balance_key, &(balance - 1));
        extend_persistent_ttl(env, &balance_key);
    }
}

/// Emitted when the admin proposes a successor.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminProposed {
    #[topic]
    pub admin: Address,
    pub new_admin: Address,
}

/// Emitted when the pending admin accepts and becomes admin.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminAccepted {
    #[topic]
    pub old_admin: Address,
    pub new_admin: Address,
}

/// Emitted when the admin cancels a pending proposal.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminProposalCancelled {
    #[topic]
    pub admin: Address,
    pub pending: Address,
}

/// Emitted when the admin revokes a token from its holder.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenRevoked {
    #[topic]
    pub admin: Address,
    pub owner: Address,
    pub token_id: u32,
}

/// Emitted by `mint`. Topics: ("mint", to). Data: `token_id`.
#[contractevent(topics = ["mint"], data_format = "single-value")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mint {
    #[topic]
    pub to: Address,
    pub token_id: u32,
}

/// Emitted by `burn`. Topics: ("burn", from). Data: `token_id`.
#[contractevent(topics = ["burn"], data_format = "single-value")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Burn {
    #[topic]
    pub from: Address,
    pub token_id: u32,
}

#[contract]
pub struct SoulboundContract;

#[contractimpl]
impl SoulboundContract {
    /// Deploy-time setup for the soulbound token collection.
    ///
    /// * `admin` — authorized account allowed to mint new tokens
    /// * `name` — name of the token collection
    /// * `symbol` — symbol/ticker for the collection
    pub fn __constructor(env: Env, admin: Address, name: String, symbol: String) {
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::Name, &name);
        env.storage().instance().set(&DataKey::Symbol, &symbol);
        extend_instance_ttl(&env);
    }

    /// Return the admin address.
    pub fn admin(env: Env) -> Address {
        env.storage().instance().get(&DataKey::Admin).unwrap()
    }

    /// Return the pending admin, if a handover has been proposed.
    pub fn pending_admin(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::PendingAdmin)
    }

    /// Step one of a handover: the current admin nominates `new_admin`.
    pub fn propose_admin(env: Env, new_admin: Address) {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        env.storage()
            .instance()
            .set(&DataKey::PendingAdmin, &new_admin);
        AdminProposed { admin, new_admin }.publish(&env);
    }

    /// Step two: the pending admin accepts and becomes the admin.
    pub fn accept_admin(env: Env) -> Result<(), Error> {
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(Error::NoPendingAdmin)?;
        pending.require_auth();
        let old_admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        env.storage().instance().set(&DataKey::Admin, &pending);
        env.storage().instance().remove(&DataKey::PendingAdmin);
        AdminAccepted {
            old_admin,
            new_admin: pending,
        }
        .publish(&env);
        Ok(())
    }

    /// The current admin withdraws a pending proposal.
    pub fn cancel_admin_proposal(env: Env) -> Result<(), Error> {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(Error::NoPendingAdmin)?;
        env.storage().instance().remove(&DataKey::PendingAdmin);
        AdminProposalCancelled { admin, pending }.publish(&env);
        Ok(())
    }

    /// Return the collection name.
    pub fn name(env: Env) -> String {
        env.storage().instance().get(&DataKey::Name).unwrap()
    }

    /// Return the collection symbol.
    pub fn symbol(env: Env) -> String {
        env.storage().instance().get(&DataKey::Symbol).unwrap()
    }

    /// Return the owner of `token_id`. Panics if the token does not exist.
    pub fn owner_of(env: Env, token_id: u32) -> Address {
        let key = DataKey::Owner(token_id);
        if let Some(owner) = env.storage().persistent().get::<_, Address>(&key) {
            extend_persistent_ttl(&env, &key);
            owner
        } else {
            panic_with_error!(&env, Error::TokenNotFound);
        }
    }

    /// Return the total number of tokens owned by `owner`.
    pub fn balance_of(env: Env, owner: Address) -> u32 {
        let key = DataKey::Balance(owner);
        if let Some(balance) = env.storage().persistent().get::<_, u32>(&key) {
            extend_persistent_ttl(&env, &key);
            balance
        } else {
            0
        }
    }

    /// Return the metadata URI for `token_id`. Panics if the token does not exist.
    pub fn token_uri(env: Env, token_id: u32) -> String {
        // Ensure token exists
        let _owner = Self::owner_of(env.clone(), token_id);
        let key = DataKey::Uri(token_id);
        if let Some(uri) = env.storage().persistent().get::<_, String>(&key) {
            extend_persistent_ttl(&env, &key);
            uri
        } else {
            String::from_str(&env, "")
        }
    }

    /// Mint a new soulbound token `token_id` with metadata `uri`, bound to `to`.
    /// Requires admin authorization.
    pub fn mint(env: Env, to: Address, token_id: u32, uri: String) {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        extend_instance_ttl(&env);

        let owner_key = DataKey::Owner(token_id);
        if env.storage().persistent().has(&owner_key) {
            panic_with_error!(&env, Error::TokenAlreadyExists);
        }

        env.storage().persistent().set(&owner_key, &to);
        extend_persistent_ttl(&env, &owner_key);

        let uri_key = DataKey::Uri(token_id);
        env.storage().persistent().set(&uri_key, &uri);
        extend_persistent_ttl(&env, &uri_key);

        let balance_key = DataKey::Balance(to.clone());
        let current_balance = Self::balance_of(env.clone(), to.clone());
        env.storage()
            .persistent()
            .set(&balance_key, &(current_balance + 1));
        extend_persistent_ttl(&env, &balance_key);

        Mint { to, token_id }.publish(&env);
    }

    /// Always rejected — soulbound tokens are permanently bound to the
    /// address they were minted to and can never change owner.
    pub fn transfer(env: Env, _from: Address, _to: Address, _token_id: u32) {
        panic_with_error!(&env, Error::NonTransferable);
    }

    /// Burn `token_id` owned by `from`.
    /// Requires `from` authorization.
    pub fn burn(env: Env, from: Address, token_id: u32) {
        from.require_auth();
        extend_instance_ttl(&env);

        let owner = Self::owner_of(env.clone(), token_id);
        if owner != from {
            panic_with_error!(&env, Error::NotAuthorized);
        }

        remove_token(&env, token_id, &from);

        Burn { from, token_id }.publish(&env);
    }

    /// Revoke `token_id` from its holder, e.g. a credential issued by mistake
    /// or one that has expired. Requires admin authorization.
    pub fn revoke(env: Env, token_id: u32) {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        extend_instance_ttl(&env);

        let owner = Self::owner_of(env.clone(), token_id);
        remove_token(&env, token_id, &owner);

        TokenRevoked {
            admin,
            owner,
            token_id,
        }
        .publish(&env);
    }
}

#[cfg(test)]
mod test;
