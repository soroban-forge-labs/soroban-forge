//! A multi-token contract (ERC1155-style) managing many token ids with
//! per-id, per-owner balances in a single contract instance.

#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, panic_with_error, Address,
    Env, String, Vec,
};

pub const DAY_IN_LEDGERS: u32 = 17280;
pub const BALANCE_TTL: u32 = 30 * DAY_IN_LEDGERS;
pub const BALANCE_TTL_THRESHOLD: u32 = BALANCE_TTL - DAY_IN_LEDGERS;
/// Instance storage (admin and metadata) is bumped to this many ledgers on
/// every state-changing call so the contract is not archived while in use.
pub const INSTANCE_TTL: u32 = 30 * DAY_IN_LEDGERS;
pub const INSTANCE_TTL_THRESHOLD: u32 = INSTANCE_TTL - DAY_IN_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    NegativeAmount = 1,
    InsufficientBalance = 2,
    MismatchedLengths = 3,
    /// `accept_admin` or `cancel_admin_proposal` called with no proposal pending.
    NoPendingAdmin = 4,
    /// `transfer_from` or `transfer_batch_from` called by an operator that is not approved for `from`.
    NotApprovedForAll = 5,
}

#[contracttype]
#[derive(Clone)]
pub struct BalanceKey {
    pub owner: Address,
    pub id: u32,
}

#[contracttype]
#[derive(Clone)]
pub struct ApprovalKey {
    pub owner: Address,
    pub operator: Address,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    PendingAdmin,
    Name,
    Symbol,
    Balance(BalanceKey),
    Approval(ApprovalKey),
    Supply(u32),
    BaseUri,
}

fn extend_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL);
}

fn check_nonnegative(env: &Env, amount: i128) {
    if amount < 0 {
        panic_with_error!(env, Error::NegativeAmount);
    }
}

fn read_balance(env: &Env, owner: &Address, id: u32) -> i128 {
    let key = DataKey::Balance(BalanceKey {
        owner: owner.clone(),
        id,
    });
    if let Some(balance) = env.storage().persistent().get::<_, i128>(&key) {
        env.storage()
            .persistent()
            .extend_ttl(&key, BALANCE_TTL_THRESHOLD, BALANCE_TTL);
        balance
    } else {
        0
    }
}

fn write_balance(env: &Env, owner: &Address, id: u32, amount: i128) {
    let key = DataKey::Balance(BalanceKey {
        owner: owner.clone(),
        id,
    });
    env.storage().persistent().set(&key, &amount);
    env.storage()
        .persistent()
        .extend_ttl(&key, BALANCE_TTL_THRESHOLD, BALANCE_TTL);
}

fn read_supply(env: &Env, id: u32) -> i128 {
    let key = DataKey::Supply(id);
    if let Some(supply) = env.storage().persistent().get::<_, i128>(&key) {
        env.storage()
            .persistent()
            .extend_ttl(&key, BALANCE_TTL_THRESHOLD, BALANCE_TTL);
        supply
    } else {
        0
    }
}

fn write_supply(env: &Env, id: u32, amount: i128) {
    let key = DataKey::Supply(id);
    env.storage().persistent().set(&key, &amount);
    env.storage()
        .persistent()
        .extend_ttl(&key, BALANCE_TTL_THRESHOLD, BALANCE_TTL);
}

fn spend_balance(env: &Env, owner: &Address, id: u32, amount: i128) {
    let balance = read_balance(env, owner, id);
    if balance < amount {
        panic_with_error!(env, Error::InsufficientBalance);
    }
    write_balance(env, owner, id, balance - amount);
}

fn receive_balance(env: &Env, owner: &Address, id: u32, amount: i128) {
    write_balance(env, owner, id, read_balance(env, owner, id) + amount);
}

fn is_approved(env: &Env, owner: &Address, operator: &Address) -> bool {
    let key = DataKey::Approval(ApprovalKey {
        owner: owner.clone(),
        operator: operator.clone(),
    });
    if let Some(approved) = env.storage().persistent().get::<_, bool>(&key) {
        env.storage()
            .persistent()
            .extend_ttl(&key, BALANCE_TTL_THRESHOLD, BALANCE_TTL);
        approved
    } else {
        false
    }
}

fn write_approval(env: &Env, owner: &Address, operator: &Address, approved: bool) {
    let key = DataKey::Approval(ApprovalKey {
        owner: owner.clone(),
        operator: operator.clone(),
    });
    if approved {
        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, BALANCE_TTL_THRESHOLD, BALANCE_TTL);
    } else {
        env.storage().persistent().remove(&key);
    }
}

/// Authorizes `operator` to move tokens out of `from`. The owner may always
/// move its own tokens; anyone else needs an approval from `from`.
fn require_operator(env: &Env, operator: &Address, from: &Address) {
    operator.require_auth();
    if operator != from && !is_approved(env, from, operator) {
        panic_with_error!(env, Error::NotApprovedForAll);
    }
}

/// Supply is only changed by mint and burn; transfers move balances but
/// leave the total for each id untouched.
fn increase_supply(env: &Env, id: u32, amount: i128) {
    write_supply(env, id, read_supply(env, id) + amount);
}

fn decrease_supply(env: &Env, id: u32, amount: i128) {
    write_supply(env, id, read_supply(env, id) - amount);
}

fn require_same_length(env: &Env, len_a: u32, len_b: u32) {
    if len_a != len_b {
        panic_with_error!(env, Error::MismatchedLengths);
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

/// Emitted on a single mint. Topics: ("mint", admin, to, id); data: amount.
#[contractevent(topics = ["mint"], data_format = "single-value")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mint {
    #[topic]
    pub admin: Address,
    #[topic]
    pub to: Address,
    #[topic]
    pub id: u32,
    pub amount: i128,
}

/// Emitted on a batch mint. Topics: ("mintbatch", admin, to); data: [ids, amounts].
#[contractevent(topics = ["mintbatch"], data_format = "vec")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MintBatch {
    #[topic]
    pub admin: Address,
    #[topic]
    pub to: Address,
    pub ids: Vec<u32>,
    pub amounts: Vec<i128>,
}

/// Emitted on a single transfer. Topics: ("transfer", from, to, id); data: amount.
#[contractevent(topics = ["transfer"], data_format = "single-value")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transfer {
    #[topic]
    pub from: Address,
    #[topic]
    pub to: Address,
    #[topic]
    pub id: u32,
    pub amount: i128,
}

/// Emitted on a batch transfer. Topics: ("xferbatch", from, to); data: [ids, amounts].
#[contractevent(topics = ["xferbatch"], data_format = "vec")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransferBatch {
    #[topic]
    pub from: Address,
    #[topic]
    pub to: Address,
    pub ids: Vec<u32>,
    pub amounts: Vec<i128>,
}

/// Emitted when an owner grants or revokes an operator. Topics: ("approval_for_all", owner, operator); data: approved.
#[contractevent(topics = ["approval_for_all"], data_format = "single-value")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalForAll {
    #[topic]
    pub owner: Address,
    #[topic]
    pub operator: Address,
    pub approved: bool,
}

/// Emitted on a single burn. Topics: ("burn", from, id); data: amount.
#[contractevent(topics = ["burn"], data_format = "single-value")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Burn {
    #[topic]
    pub from: Address,
    #[topic]
    pub id: u32,
    pub amount: i128,
}

/// Emitted on a batch burn. Topics: ("burnbatch", from); data: [ids, amounts].
#[contractevent(topics = ["burnbatch"], data_format = "vec")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BurnBatch {
    #[topic]
    pub from: Address,
    pub ids: Vec<u32>,
    pub amounts: Vec<i128>,
}

#[contract]
pub struct MultiTokenContract;

#[contractimpl]
impl MultiTokenContract {
    pub fn __constructor(env: Env, admin: Address, name: String, symbol: String) {
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::Name, &name);
        env.storage().instance().set(&DataKey::Symbol, &symbol);
        extend_instance(&env);
    }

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

    pub fn name(env: Env) -> String {
        env.storage().instance().get(&DataKey::Name).unwrap()
    }

    pub fn symbol(env: Env) -> String {
        env.storage().instance().get(&DataKey::Symbol).unwrap()
    }

    pub fn balance_of(env: Env, owner: Address, id: u32) -> i128 {
        read_balance(&env, &owner, id)
    }

    /// Admin-only: set the metadata URI template returned by `uri`.
    pub fn set_base_uri(env: Env, uri: String) {
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        extend_instance(&env);
        env.storage().instance().set(&DataKey::BaseUri, &uri);
    }

    /// Metadata URI for token `id`. Follows ERC1155: the same template is
    /// returned for every id, and clients substitute `{id}` themselves.
    pub fn uri(env: Env, _id: u32) -> String {
        env.storage()
            .instance()
            .get(&DataKey::BaseUri)
            .unwrap_or(String::from_str(&env, ""))
    }

    /// Total minted minus total burned for token `id`.
    pub fn total_supply(env: Env, id: u32) -> i128 {
        read_supply(&env, id)
    }

    pub fn balance_of_batch(env: Env, owners: Vec<Address>, ids: Vec<u32>) -> Vec<i128> {
        require_same_length(&env, owners.len(), ids.len());
        let mut balances = Vec::new(&env);
        for i in 0..owners.len() {
            balances.push_back(read_balance(
                &env,
                &owners.get(i).unwrap(),
                ids.get(i).unwrap(),
            ));
        }
        balances
    }

    pub fn mint(env: Env, to: Address, id: u32, amount: i128) {
        check_nonnegative(&env, amount);
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        extend_instance(&env);
        receive_balance(&env, &to, id, amount);
        increase_supply(&env, id, amount);
        Mint {
            admin,
            to,
            id,
            amount,
        }
        .publish(&env);
    }

    pub fn mint_batch(env: Env, to: Address, ids: Vec<u32>, amounts: Vec<i128>) {
        require_same_length(&env, ids.len(), amounts.len());
        let admin: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        extend_instance(&env);
        for i in 0..ids.len() {
            let id = ids.get(i).unwrap();
            let amount = amounts.get(i).unwrap();
            check_nonnegative(&env, amount);
            receive_balance(&env, &to, id, amount);
            increase_supply(&env, id, amount);
        }
        MintBatch {
            admin,
            to,
            ids,
            amounts,
        }
        .publish(&env);
    }

    pub fn transfer(env: Env, from: Address, to: Address, id: u32, amount: i128) {
        from.require_auth();
        extend_instance(&env);
        check_nonnegative(&env, amount);
        spend_balance(&env, &from, id, amount);
        receive_balance(&env, &to, id, amount);
        Transfer {
            from,
            to,
            id,
            amount,
        }
        .publish(&env);
    }

    pub fn transfer_batch(env: Env, from: Address, to: Address, ids: Vec<u32>, amounts: Vec<i128>) {
        from.require_auth();
        extend_instance(&env);
        require_same_length(&env, ids.len(), amounts.len());
        for i in 0..ids.len() {
            let id = ids.get(i).unwrap();
            let amount = amounts.get(i).unwrap();
            check_nonnegative(&env, amount);
            spend_balance(&env, &from, id, amount);
            receive_balance(&env, &to, id, amount);
        }
        TransferBatch {
            from,
            to,
            ids,
            amounts,
        }
        .publish(&env);
    }

    /// Grant or revoke `operator` the right to move all of `owner`'s tokens.
    /// Requires owner authorization.
    pub fn set_approval_for_all(env: Env, owner: Address, operator: Address, approved: bool) {
        owner.require_auth();
        extend_instance(&env);
        write_approval(&env, &owner, &operator, approved);
        ApprovalForAll {
            owner,
            operator,
            approved,
        }
        .publish(&env);
    }

    /// Return whether `operator` is approved to move all tokens owned by `owner`.
    pub fn is_approved_for_all(env: Env, owner: Address, operator: Address) -> bool {
        is_approved(&env, &owner, &operator)
    }

    /// Transfer `id` from `from` to `to` on behalf of `operator`.
    /// `operator` must be `from` itself or approved for `from`.
    pub fn transfer_from(
        env: Env,
        operator: Address,
        from: Address,
        to: Address,
        id: u32,
        amount: i128,
    ) {
        require_operator(&env, &operator, &from);
        extend_instance(&env);
        check_nonnegative(&env, amount);
        spend_balance(&env, &from, id, amount);
        receive_balance(&env, &to, id, amount);
        Transfer {
            from,
            to,
            id,
            amount,
        }
        .publish(&env);
    }

    /// Batch form of `transfer_from`. `operator` must be `from` itself or approved for `from`.
    pub fn transfer_batch_from(
        env: Env,
        operator: Address,
        from: Address,
        to: Address,
        ids: Vec<u32>,
        amounts: Vec<i128>,
    ) {
        require_operator(&env, &operator, &from);
        extend_instance(&env);
        require_same_length(&env, ids.len(), amounts.len());
        for i in 0..ids.len() {
            let id = ids.get(i).unwrap();
            let amount = amounts.get(i).unwrap();
            check_nonnegative(&env, amount);
            spend_balance(&env, &from, id, amount);
            receive_balance(&env, &to, id, amount);
        }
        TransferBatch {
            from,
            to,
            ids,
            amounts,
        }
        .publish(&env);
    }

    pub fn burn(env: Env, from: Address, id: u32, amount: i128) {
        from.require_auth();
        extend_instance(&env);
        check_nonnegative(&env, amount);
        spend_balance(&env, &from, id, amount);
        decrease_supply(&env, id, amount);
        Burn { from, id, amount }.publish(&env);
    }

    pub fn burn_batch(env: Env, from: Address, ids: Vec<u32>, amounts: Vec<i128>) {
        from.require_auth();
        extend_instance(&env);
        require_same_length(&env, ids.len(), amounts.len());
        for i in 0..ids.len() {
            let id = ids.get(i).unwrap();
            let amount = amounts.get(i).unwrap();
            check_nonnegative(&env, amount);
            spend_balance(&env, &from, id, amount);
            decrease_supply(&env, id, amount);
        }
        BurnBatch { from, ids, amounts }.publish(&env);
    }
}

#[cfg(test)]
mod test;
