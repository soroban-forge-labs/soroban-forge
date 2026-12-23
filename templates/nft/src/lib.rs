//! A non-fungible token (NFT) contract implementing ownership, per-token
//! metadata URIs, admin-gated minting, transfers, and burning.

#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, panic_with_error, Address,
    Env, String,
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
    /// `accept_admin` or `cancel_admin_proposal` called with no proposal pending.
    NoPendingAdmin = 4,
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
    Approved(u32),                    // operator approved for a single token
    ApprovedForAll(Address, Address), // (owner, operator) -> approved for all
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

/// Emitted when `token_id` is minted to `to`.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mint {
    #[topic]
    pub admin: Address,
    #[topic]
    pub to: Address,
    pub token_id: u32,
}

/// Emitted when `token_id` moves from `from` to `to`, including via `transfer_from`.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transfer {
    #[topic]
    pub from: Address,
    #[topic]
    pub to: Address,
    pub token_id: u32,
}

/// Emitted when `token_id` owned by `from` is burned.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Burn {
    #[topic]
    pub from: Address,
    pub token_id: u32,
}

/// Emitted when `approved` is set as the single-token operator for `token_id`.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Approve {
    #[topic]
    pub owner: Address,
    #[topic]
    pub approved: Address,
    pub token_id: u32,
}

/// Emitted when `owner` grants or revokes `operator` approval over all of its tokens.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalForAll {
    #[topic]
    pub owner: Address,
    #[topic]
    pub operator: Address,
    pub approved: bool,
}

#[contract]
pub struct NftContract;

#[contractimpl]
impl NftContract {
    /// Deploy-time setup for the NFT collection.
    ///
    /// * `admin` — authorized account allowed to mint new tokens
    /// * `name` — name of the NFT collection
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

    /// Return the total number of NFTs owned by `owner`.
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

    /// Mint a new NFT `token_id` with metadata `uri` to `to`.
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

        Mint {
            admin,
            to,
            token_id,
        }
        .publish(&env);
    }

    /// Transfer `token_id` from `from` to `to`.
    /// Requires `from` authorization.
    pub fn transfer(env: Env, from: Address, to: Address, token_id: u32) {
        from.require_auth();
        extend_instance_ttl(&env);

        let owner = Self::owner_of(env.clone(), token_id);
        if owner != from {
            panic_with_error!(&env, Error::NotAuthorized);
        }

        let owner_key = DataKey::Owner(token_id);
        env.storage().persistent().set(&owner_key, &to);
        extend_persistent_ttl(&env, &owner_key);

        let from_balance_key = DataKey::Balance(from.clone());
        let from_balance = Self::balance_of(env.clone(), from.clone());
        if from_balance > 0 {
            env.storage()
                .persistent()
                .set(&from_balance_key, &(from_balance - 1));
            extend_persistent_ttl(&env, &from_balance_key);
        }

        let to_balance_key = DataKey::Balance(to.clone());
        let to_balance = Self::balance_of(env.clone(), to.clone());
        env.storage()
            .persistent()
            .set(&to_balance_key, &(to_balance + 1));
        extend_persistent_ttl(&env, &to_balance_key);

        Transfer { from, to, token_id }.publish(&env);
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

        let owner_key = DataKey::Owner(token_id);
        env.storage().persistent().remove(&owner_key);

        let uri_key = DataKey::Uri(token_id);
        env.storage().persistent().remove(&uri_key);

        let balance_key = DataKey::Balance(from.clone());
        let balance = Self::balance_of(env.clone(), from.clone());
        if balance > 0 {
            env.storage().persistent().set(&balance_key, &(balance - 1));
            extend_persistent_ttl(&env, &balance_key);
        }

        Burn { from, token_id }.publish(&env);
    }

    /// Approve `operator` to transfer `token_id` on behalf of the owner.
    /// Requires owner authorization.
    pub fn approve(env: Env, caller: Address, to: Address, token_id: u32) {
        caller.require_auth();
        let owner = Self::owner_of(env.clone(), token_id);
        if caller != owner && !Self::is_approved_for_all(env.clone(), owner.clone(), caller.clone())
        {
            panic_with_error!(&env, Error::NotAuthorized);
        }
        extend_instance_ttl(&env);

        let key = DataKey::Approved(token_id);
        env.storage().persistent().set(&key, &to);
        extend_persistent_ttl(&env, &key);

        Approve {
            owner,
            approved: to,
            token_id,
        }
        .publish(&env);
    }

    /// Return the operator approved to transfer `token_id`, or none if no approval.
    pub fn get_approved(env: Env, token_id: u32) -> Option<Address> {
        // Ensure token exists
        let _owner = Self::owner_of(env.clone(), token_id);
        let key = DataKey::Approved(token_id);
        if let Some(approved) = env.storage().persistent().get::<_, Address>(&key) {
            extend_persistent_ttl(&env, &key);
            Some(approved)
        } else {
            None
        }
    }

    /// Approve `operator` to transfer all tokens owned by `owner`.
    /// Requires owner authorization.
    pub fn set_approval_for_all(env: Env, owner: Address, operator: Address, approved: bool) {
        owner.require_auth();
        let caller = owner;
        extend_instance_ttl(&env);

        let key = DataKey::ApprovedForAll(caller.clone(), operator.clone());
        if approved {
            env.storage().persistent().set(&key, &true);
            extend_persistent_ttl(&env, &key);
        } else {
            env.storage().persistent().remove(&key);
        }

        ApprovalForAll {
            owner: caller,
            operator,
            approved,
        }
        .publish(&env);
    }

    /// Return whether `operator` is approved to transfer all tokens owned by `owner`.
    pub fn is_approved_for_all(env: Env, owner: Address, operator: Address) -> bool {
        let key = DataKey::ApprovedForAll(owner, operator);
        if let Some(approved) = env.storage().persistent().get::<_, bool>(&key) {
            extend_persistent_ttl(&env, &key);
            approved
        } else {
            false
        }
    }

    /// Transfer `token_id` from `from` to `to` on behalf of an approved operator or owner.
    /// Requires authorization from either the owner or an approved operator.
    /// Clears single-token approval after successful transfer.
    pub fn transfer_from(env: Env, spender: Address, from: Address, to: Address, token_id: u32) {
        extend_instance_ttl(&env);
        let owner = Self::owner_of(env.clone(), token_id);
        if from != owner {
            panic_with_error!(&env, Error::NotAuthorized);
        }
        let caller = spender;

        // Authorization: must be owner, or approved for this token, or approved for all
        let is_owner = caller == owner;
        let is_approved_for_token = matches!(
            Self::get_approved(env.clone(), token_id),
            Some(approved) if approved == caller
        );
        let is_approved_for_all_tokens =
            Self::is_approved_for_all(env.clone(), owner.clone(), caller.clone());

        if !is_owner && !is_approved_for_token && !is_approved_for_all_tokens {
            panic_with_error!(&env, Error::NotAuthorized);
        }

        // Require auth from owner or approved caller
        if is_owner {
            from.require_auth();
        } else {
            caller.require_auth();
        }

        // Perform transfer
        let owner_key = DataKey::Owner(token_id);
        env.storage().persistent().set(&owner_key, &to);
        extend_persistent_ttl(&env, &owner_key);

        let from_balance_key = DataKey::Balance(from.clone());
        let from_balance = Self::balance_of(env.clone(), from.clone());
        if from_balance > 0 {
            env.storage()
                .persistent()
                .set(&from_balance_key, &(from_balance - 1));
            extend_persistent_ttl(&env, &from_balance_key);
        }

        let to_balance_key = DataKey::Balance(to.clone());
        let to_balance = Self::balance_of(env.clone(), to.clone());
        env.storage()
            .persistent()
            .set(&to_balance_key, &(to_balance + 1));
        extend_persistent_ttl(&env, &to_balance_key);

        // Clear single-token approval
        let approval_key = DataKey::Approved(token_id);
        env.storage().persistent().remove(&approval_key);

        Transfer { from, to, token_id }.publish(&env);
    }
}

#[cfg(test)]
mod test;
