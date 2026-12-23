extern crate std;

use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::{Address as _, AuthorizedFunction, Events as _, Ledger};
use soroban_sdk::{
    symbol_short, token::StellarAssetClient, token::TokenClient, vec, Address, Env, IntoVal,
    Symbol, Val,
};

/// Amounts in the allowlist, one per generated claimant.
const AMOUNTS: [i128; 4] = [100, 200, 300, 400];
const TOTAL: i128 = 1_000;

struct Tok<'a> {
    address: Address,
    client: TokenClient<'a>,
    admin: StellarAssetClient<'a>,
}

fn make_token(env: &Env) -> Tok<'_> {
    let issuer = Address::generate(env);
    let sac = env.register_stellar_asset_contract_v2(issuer);
    let address = sac.address();
    Tok {
        client: TokenClient::new(env, &address),
        admin: StellarAssetClient::new(env, &address),
        address,
    }
}

/// A four-leaf merkle tree over `(claimant, amount)` entries.
///
/// Built with the contract's *own* `leaf` and `hash_pair` (run inside the
/// contract's frame via `as_contract`), so the test can never drift from the
/// hashing rules it is meant to exercise — which is exactly what an off-chain
/// tree builder has to reproduce.
struct Tree {
    root: BytesN<32>,
    leaves: std::vec::Vec<BytesN<32>>,
    n01: BytesN<32>,
    n23: BytesN<32>,
}

impl Tree {
    fn build(env: &Env, contract_id: &Address, entries: &[(Address, i128)]) -> Tree {
        assert_eq!(entries.len(), 4, "this helper builds a four-leaf tree");
        env.as_contract(contract_id, || {
            let leaves: std::vec::Vec<BytesN<32>> = entries
                .iter()
                .map(|(claimant, amount)| {
                    MerkleAirdropContract::leaf(env.clone(), claimant.clone(), *amount)
                })
                .collect();
            let n01 = hash_pair(env, &leaves[0], &leaves[1]);
            let n23 = hash_pair(env, &leaves[2], &leaves[3]);
            let root = hash_pair(env, &n01, &n23);
            Tree {
                root,
                leaves,
                n01,
                n23,
            }
        })
    }

    /// Sibling hashes from leaf `index` up to the root.
    fn proof(&self, env: &Env, index: usize) -> Vec<BytesN<32>> {
        let sibling = self.leaves[index ^ 1].clone();
        let uncle = if index < 2 {
            self.n23.clone()
        } else {
            self.n01.clone()
        };
        vec![env, sibling, uncle]
    }
}

struct Fixture<'a> {
    contract: MerkleAirdropContractClient<'a>,
    contract_id: Address,
    token: Tok<'a>,
    admin: Address,
    claimants: std::vec::Vec<Address>,
    tree: Tree,
}

fn setup(env: &Env) -> Fixture<'_> {
    env.mock_all_auths();

    let token = make_token(env);
    let admin = Address::generate(env);
    token.admin.mint(&admin, &TOTAL);

    let claimants: std::vec::Vec<Address> =
        (0..AMOUNTS.len()).map(|_| Address::generate(env)).collect();
    let entries: std::vec::Vec<(Address, i128)> = claimants
        .iter()
        .cloned()
        .zip(AMOUNTS.iter().copied())
        .collect();

    let contract_id = env.register(MerkleAirdropContract, ());
    let contract = MerkleAirdropContractClient::new(env, &contract_id);

    let tree = Tree::build(env, &contract_id, &entries);
    contract.initialize(&admin, &token.address, &tree.root);
    assert!(env
        .auths()
        .iter()
        .any(|(address, invocation)| address == &admin
            && invocation.function
                == AuthorizedFunction::Contract((
                    contract_id.clone(),
                    Symbol::new(env, "initialize"),
                    (&admin, &token.address, &tree.root).into_val(env)
                ))));
    contract.fund(&TOTAL);
    assert!(env
        .auths()
        .iter()
        .any(|(address, invocation)| address == &admin
            && invocation.function
                == AuthorizedFunction::Contract((
                    contract_id.clone(),
                    symbol_short!("fund"),
                    (&TOTAL,).into_val(env)
                ))));

    Fixture {
        contract,
        contract_id,
        token,
        admin,
        claimants,
        tree,
    }
}

#[test]
fn eligible_address_claims_its_amount() {
    let env = Env::default();
    let f = setup(&env);
    let claimant = f.claimants[0].clone();
    let proof = f.tree.proof(&env, 0);

    assert!(!f.contract.has_claimed(&claimant));
    assert!(f.contract.verify(&claimant, &AMOUNTS[0], &proof));

    assert_eq!(f.contract.claim(&claimant, &AMOUNTS[0], &proof), AMOUNTS[0]);
    assert!(env
        .auths()
        .iter()
        .any(|(address, invocation)| address == &claimant
            && invocation.function
                == AuthorizedFunction::Contract((
                    f.contract_id.clone(),
                    symbol_short!("claim"),
                    (&claimant, &AMOUNTS[0], &proof).into_val(&env)
                ))));

    assert_eq!(f.token.client.balance(&claimant), AMOUNTS[0]);
    assert!(f.contract.has_claimed(&claimant));
    assert_eq!(f.contract.claimed_amount(&claimant), AMOUNTS[0]);
    assert_eq!(f.token.client.balance(&f.contract_id), TOTAL - AMOUNTS[0]);
}

#[test]
fn every_eligible_address_can_claim_exactly_its_entry() {
    let env = Env::default();
    let f = setup(&env);

    for (index, amount) in AMOUNTS.iter().copied().enumerate() {
        let claimant = f.claimants[index].clone();
        let proof = f.tree.proof(&env, index);
        assert_eq!(f.contract.claim(&claimant, &amount, &proof), amount);
        assert_eq!(f.token.client.balance(&claimant), amount);
    }

    // The allowlist sums to exactly the funded amount.
    assert_eq!(f.token.client.balance(&f.contract_id), 0);
}

#[test]
#[should_panic]
fn claiming_twice_is_rejected() {
    let env = Env::default();
    let f = setup(&env);
    let claimant = f.claimants[1].clone();
    let proof = f.tree.proof(&env, 1);

    f.contract.claim(&claimant, &AMOUNTS[1], &proof);
    f.contract.claim(&claimant, &AMOUNTS[1], &proof);
}

#[test]
#[should_panic]
fn a_proof_from_another_leaf_is_rejected() {
    let env = Env::default();
    let f = setup(&env);
    let claimant = f.claimants[0].clone();
    // Leaf 2's proof does not reconstruct the root from leaf 0.
    let wrong_proof = f.tree.proof(&env, 2);

    f.contract.claim(&claimant, &AMOUNTS[0], &wrong_proof);
}

#[test]
#[should_panic]
fn inflating_the_amount_invalidates_the_proof() {
    let env = Env::default();
    let f = setup(&env);
    let claimant = f.claimants[0].clone();
    let proof = f.tree.proof(&env, 0);

    // The amount is hashed into the leaf, so asking for more breaks the proof.
    f.contract.claim(&claimant, &(AMOUNTS[0] + 1), &proof);
}

#[test]
fn an_address_outside_the_allowlist_is_not_eligible() {
    let env = Env::default();
    let f = setup(&env);
    let stranger = Address::generate(&env);
    let proof = f.tree.proof(&env, 0);

    assert!(!f.contract.verify(&stranger, &AMOUNTS[0], &proof));
    assert!(!f.contract.has_claimed(&stranger));
}

#[test]
fn admin_sweeps_what_is_left_after_the_window() {
    let env = Env::default();
    let f = setup(&env);
    let claimant = f.claimants[0].clone();
    let proof = f.tree.proof(&env, 0);
    f.contract.claim(&claimant, &AMOUNTS[0], &proof);

    let left = TOTAL - AMOUNTS[0];
    assert_eq!(f.contract.sweep(), left);
    assert!(env
        .auths()
        .iter()
        .any(|(address, invocation)| address == &f.admin
            && invocation.function
                == AuthorizedFunction::Contract((
                    f.contract_id.clone(),
                    symbol_short!("sweep"),
                    ().into_val(&env)
                ))));
    assert_eq!(f.token.client.balance(&f.admin), left);
    assert_eq!(f.token.client.balance(&f.contract_id), 0);
}

#[test]
#[should_panic]
fn initialize_twice_is_rejected() {
    let env = Env::default();
    let f = setup(&env);
    f.contract
        .initialize(&f.admin, &f.token.address, &f.tree.root);
}

#[test]
fn an_attacker_cannot_reinitialize_to_take_over_and_sweep() {
    let env = Env::default();
    let f = setup(&env);
    let attacker = Address::generate(&env);
    let attacker_root = BytesN::from_array(&env, &[7_u8; 32]);

    let result = f
        .contract
        .try_initialize(&attacker, &f.token.address, &attacker_root);
    assert!(result.is_err(), "re-initialization must fail");

    // Admin and root are unchanged, so the sweep still pays the real admin.
    assert_eq!(f.contract.admin(), f.admin);
    assert_eq!(f.contract.root(), f.tree.root);
    assert_eq!(f.contract.sweep(), TOTAL);
    assert_eq!(f.token.client.balance(&f.admin), TOTAL);
    assert_eq!(f.token.client.balance(&attacker), 0);
}

#[test]
#[should_panic]
fn sweep_before_deadline_is_rejected() {
    use soroban_sdk::testutils::Ledger as _;
    let env = Env::default();
    let f = setup(&env);
    env.ledger().with_mut(|li| li.timestamp = 1_000);
    f.contract.set_deadline(&2_000);
    f.contract.sweep();
}

#[test]
fn instance_storage_outlives_the_default_ttl() {
    let env = Env::default();
    let f = setup(&env);

    // Well past the default instance TTL, but within the extended one.
    env.ledger().with_mut(|li| li.sequence_number += 100_000);

    let new_root = BytesN::from_array(&env, &[7; 32]);
    f.contract.set_root(&new_root);
    assert!(env
        .auths()
        .iter()
        .any(|(address, invocation)| address == &f.admin
            && invocation.function
                == AuthorizedFunction::Contract((
                    f.contract_id.clone(),
                    symbol_short!("set_root"),
                    (&new_root,).into_val(&env)
                ))));
    assert_eq!(f.contract.root(), new_root);

    let ttl = env.as_contract(&f.contract_id, || env.storage().instance().get_ttl());
    assert!(
        ttl >= INSTANCE_TTL_THRESHOLD,
        "instance TTL was not extended: {}",
        ttl
    );
}

#[test]
fn admin_handover_propose_then_accept() {
    let env = Env::default();
    let f = setup(&env);
    let new_admin = Address::generate(&env);

    assert_eq!(f.contract.pending_admin(), None);
    f.contract.propose_admin(&new_admin);
    // Proposing alone changes nothing.
    assert_eq!(f.contract.admin(), f.admin);
    assert_eq!(f.contract.pending_admin(), Some(new_admin.clone()));

    f.contract.accept_admin();
    assert_eq!(f.contract.admin(), new_admin);
    assert_eq!(f.contract.pending_admin(), None);

    // The new admin now holds the admin powers.
    assert_eq!(f.contract.sweep(), TOTAL);
    assert_eq!(f.token.client.balance(&new_admin), TOTAL);
}

#[test]
fn admin_proposal_can_be_cancelled() {
    let env = Env::default();
    let f = setup(&env);
    let new_admin = Address::generate(&env);

    f.contract.propose_admin(&new_admin);
    f.contract.cancel_admin_proposal();
    assert_eq!(f.contract.pending_admin(), None);
    assert_eq!(f.contract.admin(), f.admin);

    // Nothing left to accept or cancel.
    assert_eq!(
        f.contract.try_accept_admin().unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(Error::NoPendingAdmin as u32)
    );
    assert_eq!(
        f.contract.try_cancel_admin_proposal().unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(Error::NoPendingAdmin as u32)
    );
}

#[test]
fn accept_admin_without_proposal_fails() {
    let env = Env::default();
    let f = setup(&env);
    assert_eq!(
        f.contract.try_accept_admin().unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(Error::NoPendingAdmin as u32)
    );
}

#[test]
fn non_pending_address_cannot_accept_admin() {
    use soroban_sdk::testutils::{MockAuth, MockAuthInvoke};
    let env = Env::default();
    let f = setup(&env);
    let pending = Address::generate(&env);
    let intruder = Address::generate(&env);
    f.contract.propose_admin(&pending);

    // Only the intruder authorizes; the pending admin's auth is missing.
    let result = f
        .contract
        .mock_auths(&[MockAuth {
            address: &intruder,
            invoke: &MockAuthInvoke {
                contract: &f.contract_id,
                fn_name: "accept_admin",
                args: ().into_val(&env),
                sub_invokes: &[],
            },
        }])
        .try_accept_admin();
    assert!(result.is_err(), "only the pending admin may accept");
    assert_eq!(f.contract.admin(), f.admin);
    assert_eq!(f.contract.pending_admin(), Some(pending));
}

#[test]
fn non_admin_cannot_propose_admin() {
    use soroban_sdk::testutils::{MockAuth, MockAuthInvoke};
    let env = Env::default();
    let f = setup(&env);
    let intruder = Address::generate(&env);

    let result = f
        .contract
        .mock_auths(&[MockAuth {
            address: &intruder,
            invoke: &MockAuthInvoke {
                contract: &f.contract_id,
                fn_name: "propose_admin",
                args: (&intruder,).into_val(&env),
                sub_invokes: &[],
            },
        }])
        .try_propose_admin(&intruder);
    assert!(result.is_err(), "only the admin may propose");
    assert_eq!(f.contract.pending_admin(), None);
}

/// Assert that the contract's only event from the last call has these topics
/// and data. Events from other contracts, such as the token, are ignored.
fn assert_own_event(env: &Env, id: &Address, topics: impl IntoVal<Env, Vec<Val>>, data: Val) {
    let expected = (id.clone(), topics.into_val(env), data);
    assert_eq!(
        env.events().all().filter_by_contract(id),
        vec![env, expected]
    );
}

#[test]
fn airdrop_lifecycle_publishes_events() {
    let env = Env::default();
    let f = setup(&env);
    let id = &f.contract_id;

    f.token.admin.mint(&f.admin, &50);
    f.contract.fund(&50);
    assert_own_event(
        &env,
        id,
        (symbol_short!("fund"), f.admin.clone()),
        50_i128.into_val(&env),
    );

    let deadline = env.ledger().timestamp() + 1_000;
    f.contract.set_deadline(&deadline);
    assert_own_event(
        &env,
        id,
        (symbol_short!("deadline"), f.admin.clone()),
        deadline.into_val(&env),
    );

    let claimant = f.claimants[0].clone();
    f.contract
        .claim(&claimant, &AMOUNTS[0], &f.tree.proof(&env, 0));
    assert_own_event(
        &env,
        id,
        (symbol_short!("claim"), claimant),
        AMOUNTS[0].into_val(&env),
    );

    let new_root = BytesN::from_array(&env, &[7; 32]);
    f.contract.set_root(&new_root);
    assert_own_event(
        &env,
        id,
        (symbol_short!("set_root"), f.admin.clone()),
        new_root.into_val(&env),
    );

    env.ledger().with_mut(|li| li.timestamp = deadline);
    f.contract.sweep();
    assert_own_event(
        &env,
        id,
        (symbol_short!("sweep"), f.admin.clone()),
        (TOTAL + 50 - AMOUNTS[0]).into_val(&env),
    );
}
