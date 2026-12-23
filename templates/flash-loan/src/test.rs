use super::*;
use soroban_sdk::testutils::Events as _;
use soroban_sdk::testutils::{Address as _, Ledger as _, MockAuth, MockAuthInvoke};
use soroban_sdk::{
    symbol_short, token::StellarAssetClient, token::TokenClient, vec, Address, Env, IntoVal,
    InvokeError, Val, Vec,
};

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

const FEE_BPS: u32 = 30; // 0.30%
/// A high fee so accrual survives the integer rounding in share accounting.
const HIGH_FEE_BPS: u32 = 1_000; // 10%
const POOL_LIQUIDITY: i128 = 1_000_000;
const BORROWER_RESERVES: i128 = 10_000;
const LOAN: i128 = 100_000;
const LOAN_FEE: i128 = 300; // 30 bps of 100_000

/// The pool reports failures by panicking with a [`Error`] variant, so a
/// `try_` call surfaces it as a raw host error rather than the enum. This
/// turns a variant into the value to compare against.
fn contract_err(error: Error) -> Result<soroban_sdk::Error, InvokeError> {
    Ok(soroban_sdk::Error::from_contract_error(error as u32))
}

/// Storage keys for the example borrowers below.
#[contracttype]
pub enum BorrowerKey {
    Pool,
    SeenBalance,
}

/// A well-behaved borrower: repays principal + fee out of its own reserves.
///
/// This is the shape a real borrower takes — the arbitrage or liquidation that
/// makes the loan worth taking would go where the comment is.
#[contract]
pub struct GoodBorrower;

#[contractimpl]
impl GoodBorrower {
    pub fn __constructor(env: Env, pool: Address) {
        env.storage().instance().set(&BorrowerKey::Pool, &pool);
    }

    pub fn exec(env: Env, pool: Address, token: Address, amount: i128, fee: i128) {
        // `exec` is public: anyone can call it with arguments they chose. Two
        // checks make that harmless. First, the pool must be the one we were
        // deployed against — a caller cannot point us at their own "pool".
        let expected: Address = env.storage().instance().get(&BorrowerKey::Pool).unwrap();
        assert_eq!(pool, expected, "callback from an unexpected pool");
        // Second, the pool must actually be the caller. A contract address's
        // authorization is satisfied by it being the direct caller, so this
        // holds during a real loan and fails for a direct call by anyone else.
        pool.require_auth();

        let client = token::Client::new(&env, &token);
        let me = env.current_contract_address();

        // Record what we hold mid-loan so a test can prove the funds really
        // arrived before the pool's repayment check ran.
        env.storage()
            .instance()
            .set(&BorrowerKey::SeenBalance, &client.balance(&me));

        // ... put the strategy here: arbitrage, liquidation, collateral swap.

        client.transfer(&me, &pool, &(amount + fee));
    }

    pub fn seen_balance(env: Env) -> i128 {
        env.storage()
            .instance()
            .get(&BorrowerKey::SeenBalance)
            .unwrap_or(0)
    }
}

/// A borrower that keeps the money. Every loan to it must revert.
#[contract]
pub struct BadBorrower;

#[contractimpl]
impl BadBorrower {
    pub fn exec(_env: Env, _pool: Address, _token: Address, _amount: i128, _fee: i128) {
        // Deliberately does nothing: the borrowed funds stay right here.
    }
}

/// Returns the principal but pockets the fee — repayment must be exact.
#[contract]
pub struct StingyBorrower;

#[contractimpl]
impl StingyBorrower {
    pub fn exec(env: Env, pool: Address, token: Address, amount: i128, _fee: i128) {
        let client = token::Client::new(&env, &token);
        client.transfer(&env.current_contract_address(), &pool, &amount);
    }
}

/// Tries to take a second loan while still inside the first one's callback.
#[contract]
pub struct ReentrantBorrower;

#[contractimpl]
impl ReentrantBorrower {
    pub fn exec(env: Env, pool: Address, token: Address, amount: i128, fee: i128) {
        let me = env.current_contract_address();
        FlashLoanPoolClient::new(&env, &pool).flash_loan(&me, &amount);
        let client = token::Client::new(&env, &token);
        client.transfer(&me, &pool, &(amount + fee));
    }
}

struct Fixture<'a> {
    pool: FlashLoanPoolClient<'a>,
    pool_id: Address,
    token: TokenClient<'a>,
    token_id: Address,
    admin: Address,
}

fn setup(env: &Env) -> Fixture<'_> {
    env.mock_all_auths();

    let issuer = Address::generate(env);
    let token_id = env.register_stellar_asset_contract_v2(issuer).address();
    let admin = Address::generate(env);
    let pool_id = env.register(FlashLoanPool, (admin.clone(), token_id.clone(), FEE_BPS));

    // The admin seeds the pool through `deposit`, which mints LP shares to the
    // admin. Minting straight to the contract would leave the pool funded with
    // no one able to withdraw — every token must be backed by a share.
    StellarAssetClient::new(env, &token_id).mint(&admin, &POOL_LIQUIDITY);
    FlashLoanPoolClient::new(env, &pool_id).deposit(&admin, &POOL_LIQUIDITY);

    Fixture {
        pool: FlashLoanPoolClient::new(env, &pool_id),
        pool_id,
        token: TokenClient::new(env, &token_id),
        token_id,
        admin,
    }
}

/// Register a borrower contract and give it reserves to pay fees from.
fn register_borrower(env: &Env, fx: &Fixture, funded: bool) -> Address {
    let id = env.register(GoodBorrower, (fx.pool_id.clone(),));
    if funded {
        StellarAssetClient::new(&env, &fx.token_id).mint(&id, &BORROWER_RESERVES);
    }
    id
}

/// A pool with no seed liquidity: the first caller to deposit owns 100% of
/// it, which makes fee accrual to a single LP unambiguous.
struct EmptyPool<'a> {
    pool: FlashLoanPoolClient<'a>,
    pool_id: Address,
    token: TokenClient<'a>,
    token_id: Address,
}

fn empty_pool(env: &Env, fee_bps: u32) -> EmptyPool<'_> {
    env.mock_all_auths();

    let issuer = Address::generate(env);
    let token_id = env.register_stellar_asset_contract_v2(issuer).address();
    let admin = Address::generate(env);
    let pool_id = env.register(FlashLoanPool, (admin, token_id.clone(), fee_bps));

    EmptyPool {
        pool: FlashLoanPoolClient::new(env, &pool_id),
        pool_id,
        token: TokenClient::new(env, &token_id),
        token_id,
    }
}

#[test]
fn repaying_borrower_completes_the_loan() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = register_borrower(&env, &fx, true);

    assert_eq!(fx.pool.fee_for(&LOAN), LOAN_FEE);
    fx.pool.flash_loan(&borrower, &LOAN);

    // The pool is up exactly one fee; the borrower paid it out of reserves.
    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY + LOAN_FEE);
    assert_eq!(fx.token.balance(&borrower), BORROWER_RESERVES - LOAN_FEE);
}

#[test]
fn borrower_holds_the_funds_during_the_callback() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = register_borrower(&env, &fx, true);

    fx.pool.flash_loan(&borrower, &LOAN);

    // The principal really was in the borrower's hands mid-call — the loan is
    // not an accounting trick.
    let seen = GoodBorrowerClient::new(&env, &borrower).seen_balance();
    assert_eq!(seen, BORROWER_RESERVES + LOAN);
}

#[test]
#[should_panic]
fn non_repaying_borrower_reverts() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = env.register(BadBorrower, ());

    fx.pool.flash_loan(&borrower, &LOAN);
}

#[test]
fn non_repaying_borrower_leaves_no_trace() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = env.register(BadBorrower, ());

    // Same failure as above, caught so we can inspect the aftermath.
    assert_eq!(
        fx.pool.try_flash_loan(&borrower, &LOAN),
        Err(contract_err(Error::NotRepaid))
    );

    // The transfer that funded the loan was rolled back with the panic: the
    // borrower never got to keep a stroop. This is the whole security model.
    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY);
    assert_eq!(fx.token.balance(&borrower), 0);
}

#[test]
fn partial_repayment_reverts() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = env.register(StingyBorrower, ());
    StellarAssetClient::new(&env, &fx.token_id).mint(&borrower, &BORROWER_RESERVES);

    // Returning the principal is not enough — the fee is part of repayment.
    assert_eq!(
        fx.pool.try_flash_loan(&borrower, &LOAN),
        Err(contract_err(Error::NotRepaid))
    );
    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY);
    assert_eq!(fx.token.balance(&borrower), BORROWER_RESERVES);
}

#[test]
fn back_to_back_loans_accumulate_fees() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = register_borrower(&env, &fx, true);

    fx.pool.flash_loan(&borrower, &LOAN);
    fx.pool.flash_loan(&borrower, &LOAN);

    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY + 2 * LOAN_FEE);
    assert_eq!(
        fx.token.balance(&borrower),
        BORROWER_RESERVES - 2 * LOAN_FEE
    );
}

#[test]
fn zero_amount_is_rejected() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = register_borrower(&env, &fx, true);

    assert_eq!(
        fx.pool.try_flash_loan(&borrower, &0),
        Err(contract_err(Error::InvalidAmount))
    );
}

#[test]
fn loan_larger_than_liquidity_is_rejected() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = register_borrower(&env, &fx, true);

    assert_eq!(
        fx.pool.try_flash_loan(&borrower, &(POOL_LIQUIDITY + 1)),
        Err(contract_err(Error::InsufficientLiquidity))
    );
    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY);
}

#[test]
fn fee_is_rounded_up() {
    let env = Env::default();
    let fx = setup(&env);

    // 30 bps of 1 unit is 0.003 — rounded in the pool's favour, never to zero.
    assert_eq!(fx.pool.fee_for(&1), 1);
    assert_eq!(fx.pool.fee_for(&10_000), 30);
    assert_eq!(fx.pool.fee_for(&10_001), 31);
}

#[test]
fn deposit_and_withdraw_move_liquidity() {
    let env = Env::default();
    let fx = setup(&env);
    let lender = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&lender, &50_000);

    fx.pool.deposit(&lender, &50_000);
    assert_eq!(fx.pool.balance(), POOL_LIQUIDITY + 50_000);

    // The admin redeems 20k of their 1M shares; the pool drops by that amount.
    fx.pool.withdraw(&fx.admin, &20_000);
    assert_eq!(fx.pool.balance(), POOL_LIQUIDITY + 50_000 - 20_000);
    assert_eq!(fx.token.balance(&fx.admin), 20_000);
}

#[test]
#[should_panic]
fn constructor_rejects_a_fee_above_the_cap() {
    let env = Env::default();
    env.mock_all_auths();
    let issuer = Address::generate(&env);
    let token_id = env.register_stellar_asset_contract_v2(issuer).address();
    let admin = Address::generate(&env);

    env.register(FlashLoanPool, (admin, token_id, MAX_FEE_BPS + 1));
}

#[test]
fn reentering_the_pool_during_the_callback_is_rejected() {
    use soroban_sdk::xdr::{ScErrorCode, ScErrorType};

    let env = Env::default();
    let fx = setup(&env);
    let borrower = env.register(ReentrantBorrower, ());
    StellarAssetClient::new(&env, &fx.token_id).mint(&borrower, &BORROWER_RESERVES);

    // Note the error: `Context, InvalidAction` is a *host* error, not one of
    // this contract's variants. Soroban refuses to call a contract already on
    // the call stack, so the pool cannot be re-entered mid-callback — no
    // reentrancy guard of our own is involved. Do not carry that assumption
    // to platforms that lack it.
    assert_eq!(
        fx.pool.try_flash_loan(&borrower, &LOAN),
        Err(Ok(soroban_sdk::Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction
        )))
    );
    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY);
}

#[test]
fn the_loan_path_needs_no_external_authorization() {
    let env = Env::default();
    let fx = setup(&env);
    let borrower = register_borrower(&env, &fx, true);

    // Drop the mocked authorizations `setup` installed: nothing in the loan
    // path needs a signature. The pool moves its own funds because it is the
    // caller of the token contract, and the `pool.require_auth()` inside the
    // borrower's callback is satisfied by the pool being the direct caller.
    // That is what makes the check in `GoodBorrower::exec` a real guard
    // rather than decoration.
    env.set_auths(&[]);
    fx.pool.flash_loan(&borrower, &LOAN);

    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY + LOAN_FEE);
}

#[test]
fn a_non_admin_depositor_can_redeem_with_fees() {
    let env = Env::default();
    // A pool seeded only by the LP we are testing, so they own 100% of every
    // fee and rounding cannot hide the accrual.
    let ep = empty_pool(&env, HIGH_FEE_BPS);
    let lp = Address::generate(&env);
    StellarAssetClient::new(&env, &ep.token_id).mint(&lp, &100_000);
    ep.pool.deposit(&lp, &100_000);

    // A loan accrues a fee to the whole pool — and the LP owns the whole pool.
    let borrower = env.register(GoodBorrower, (ep.pool_id.clone(),));
    StellarAssetClient::new(&env, &ep.token_id).mint(&borrower, &BORROWER_RESERVES);
    let loan_fee = ep.pool.fee_for(&LOAN);
    ep.pool.flash_loan(&borrower, &LOAN);

    // The LP redeems their entire position. They get back their principal
    // plus the entire fee, since no one else shares the pool.
    let total = ep.pool.balance();
    ep.pool.withdraw(&lp, &total);
    assert_eq!(ep.token.balance(&lp), 100_000 + loan_fee);
    assert_eq!(ep.pool.shares(&lp), 0);
    assert_eq!(ep.pool.total_shares(), 0);
    assert_eq!(ep.pool.balance(), 0);
}

#[test]
fn depositor_withdraws_more_than_deposited_because_of_fees() {
    let env = Env::default();
    let ep = empty_pool(&env, HIGH_FEE_BPS);
    let lp = Address::generate(&env);
    StellarAssetClient::new(&env, &ep.token_id).mint(&lp, &100_000);
    ep.pool.deposit(&lp, &100_000);

    let borrower = env.register(GoodBorrower, (ep.pool_id.clone(),));
    StellarAssetClient::new(&env, &ep.token_id).mint(&borrower, &BORROWER_RESERVES);
    ep.pool.flash_loan(&borrower, &LOAN);

    // Full redemption returns strictly more than the deposit.
    ep.pool.withdraw(&lp, &100_000);
    assert!(ep.token.balance(&lp) > 100_000);
}

#[test]
#[should_panic]
fn a_non_shareholder_cannot_withdraw() {
    let env = Env::default();
    let fx = setup(&env);
    let stranger = Address::generate(&env);

    // No deposit, no shares — the only path into the pool is deposit.
    assert_eq!(fx.pool.shares(&stranger), 0);
    fx.pool.withdraw(&stranger, &1_000);
}

#[test]
fn a_shareholder_cannot_withdraw_more_than_their_share() {
    let env = Env::default();
    let fx = setup(&env);
    let lp = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&lp, &100_000);
    fx.pool.deposit(&lp, &100_000);

    // The LP owns 100k of 1.1M ≈ 9%. Asking for more than that fails.
    assert_eq!(
        fx.pool.try_withdraw(&lp, &1_000_000),
        Err(contract_err(Error::InsufficientLiquidity))
    );
}

#[test]
fn deposit_then_full_redeem_returns_principal() {
    let env = Env::default();
    let fx = setup(&env);
    let lp = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&lp, &50_000);
    fx.pool.deposit(&lp, &50_000);

    fx.pool.withdraw(&lp, &50_000);
    assert_eq!(fx.token.balance(&lp), 50_000);
    assert_eq!(fx.pool.shares(&lp), 0);
    assert_eq!(fx.pool.total_shares(), POOL_LIQUIDITY);
}

#[test]
fn second_depositor_gets_proportional_shares() {
    let env = Env::default();
    let fx = setup(&env);
    let lp = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&lp, &100_000);
    fx.pool.deposit(&lp, &100_000);

    // Pool holds 1.1M backed by 1M shares; the LP holds 100_000 / 1.1M ≈
    // 90_909 shares. Full redemption returns exactly their deposit (no fees
    // have accrued), proving the price mechanism is fair, not arbitrary.
    fx.pool.withdraw(&lp, &100_000);
    assert_eq!(fx.token.balance(&lp), 100_000);
}

#[test]
fn admin_can_propose_and_pending_admin_accepts() {
    let env = Env::default();
    let fx = setup(&env);
    let new_admin = Address::generate(&env);

    fx.pool.propose_admin(&new_admin);
    // Proposing alone changes nothing.
    assert_eq!(fx.pool.admin(), fx.admin);
    assert_eq!(fx.pool.pending_admin(), Some(new_admin.clone()));

    fx.pool.accept_admin();
    assert_eq!(fx.pool.admin(), new_admin);
    assert_eq!(fx.pool.pending_admin(), None);
}

#[test]
fn admin_can_cancel_a_proposal() {
    let env = Env::default();
    let fx = setup(&env);
    let new_admin = Address::generate(&env);

    fx.pool.propose_admin(&new_admin);
    fx.pool.cancel_admin_proposal();

    assert_eq!(fx.pool.pending_admin(), None);
    assert_eq!(fx.pool.admin(), fx.admin);
    // Nothing is left to accept.
    assert_eq!(
        fx.pool.try_accept_admin(),
        Err(contract_err(Error::NoPendingAdmin))
    );
}

#[test]
fn accept_without_a_proposal_fails() {
    let env = Env::default();
    let fx = setup(&env);
    assert_eq!(
        fx.pool.try_accept_admin(),
        Err(contract_err(Error::NoPendingAdmin))
    );
    assert_eq!(
        fx.pool.try_cancel_admin_proposal(),
        Err(contract_err(Error::NoPendingAdmin))
    );
}

#[test]
fn a_non_pending_address_cannot_accept() {
    let env = Env::default();
    let fx = setup(&env);
    let new_admin = Address::generate(&env);
    let stranger = Address::generate(&env);
    fx.pool.propose_admin(&new_admin);

    // Only the stranger authorizes the call; the pending admin does not.
    fx.pool
        .mock_auths(&[MockAuth {
            address: &stranger,
            invoke: &MockAuthInvoke {
                contract: &fx.pool_id,
                fn_name: "accept_admin",
                args: soroban_sdk::Vec::new(&env),
                sub_invokes: &[],
            },
        }])
        .try_accept_admin()
        .unwrap_err();

    assert_eq!(fx.pool.admin(), fx.admin);
    assert_eq!(fx.pool.pending_admin(), Some(new_admin));
}

#[test]
fn only_the_admin_can_propose() {
    let env = Env::default();
    let fx = setup(&env);
    let stranger = Address::generate(&env);

    fx.pool
        .mock_auths(&[MockAuth {
            address: &stranger,
            invoke: &MockAuthInvoke {
                contract: &fx.pool_id,
                fn_name: "propose_admin",
                args: (stranger.clone(),).into_val(&env),
                sub_invokes: &[],
            },
        }])
        .try_propose_admin(&stranger)
        .unwrap_err();

    assert_eq!(fx.pool.pending_admin(), None);
}

#[test]
fn handover_publishes_events() {
    let env = Env::default();
    let fx = setup(&env);
    let new_admin = Address::generate(&env);

    fx.pool.propose_admin(&new_admin);
    let propose = (
        fx.pool_id.clone(),
        (symbol_short!("adm_prop"), fx.admin.clone()).into_val(&env),
        new_admin.clone().into_val(&env),
    );
    assert_eq!(all_events(&env), soroban_sdk::vec![&env, propose]);

    fx.pool.accept_admin();
    let accept = (
        fx.pool_id.clone(),
        (symbol_short!("adm_acc"), fx.admin.clone()).into_val(&env),
        new_admin.clone().into_val(&env),
    );
    assert_eq!(all_events(&env), soroban_sdk::vec![&env, accept]);
}

#[test]
fn cancel_publishes_an_event() {
    let env = Env::default();
    let fx = setup(&env);
    let new_admin = Address::generate(&env);

    fx.pool.propose_admin(&new_admin);
    fx.pool.cancel_admin_proposal();
    let cancel = (
        fx.pool_id.clone(),
        (symbol_short!("adm_canc"), fx.admin.clone()).into_val(&env),
        new_admin.into_val(&env),
    );
    assert_eq!(all_events(&env), soroban_sdk::vec![&env, cancel]);
}

fn advance_ledgers(env: &Env, count: u32) {
    env.ledger().with_mut(|ledger| {
        ledger.sequence_number += count;
    });
}

fn instance_ttl(env: &Env, pool: &Address) -> u32 {
    use soroban_sdk::testutils::storage::Instance as _;
    env.as_contract(pool, || env.storage().instance().get_ttl())
}

fn shares_ttl(env: &Env, pool: &Address, who: &Address) -> u32 {
    use soroban_sdk::testutils::storage::Persistent as _;
    env.as_contract(pool, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Shares(who.clone()))
    })
}

#[test]
fn pool_state_survives_past_the_default_ttl() {
    let env = Env::default();
    let fx = setup(&env);
    let default_ttl = env.ledger().get().min_persistent_entry_ttl;

    // Inspect lifetimes before advancing: the SDK's test-only auto-restore
    // would otherwise turn a lapsed entry into a false passing assertion.
    assert!(instance_ttl(&env, &fx.pool_id) > default_ttl);
    assert!(shares_ttl(&env, &fx.pool_id, &fx.admin) > default_ttl);

    advance_ledgers(&env, default_ttl + 1);

    // Every entry the pool reads is still live: settings, accounting and the
    // admin's LP position.
    assert_eq!(fx.pool.fee_bps(), FEE_BPS);
    assert_eq!(fx.pool.total_shares(), POOL_LIQUIDITY);
    assert_eq!(fx.pool.shares(&fx.admin), POOL_LIQUIDITY);

    // And the hot paths still work: a loan accrues a fee, a withdrawal pays
    // out at the current share price.
    let borrower = register_borrower(&env, &fx, true);
    fx.pool.flash_loan(&borrower, &LOAN);
    assert_eq!(fx.token.balance(&fx.pool_id), POOL_LIQUIDITY + LOAN_FEE);

    fx.pool.withdraw(&fx.admin, &1_000);
    assert_eq!(fx.token.balance(&fx.admin), 1_000);
    assert_eq!(fx.pool.shares(&fx.admin), POOL_LIQUIDITY - 1_000);
}

#[test]
fn every_state_change_renews_the_instance() {
    let env = Env::default();
    let fx = setup(&env);
    let lender = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&lender, &10_000);
    let borrower = register_borrower(&env, &fx, true);

    assert_eq!(instance_ttl(&env, &fx.pool_id), TTL_EXTEND_TO);

    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    fx.pool.deposit(&lender, &10_000);
    assert_eq!(instance_ttl(&env, &fx.pool_id), TTL_EXTEND_TO);

    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    fx.pool.flash_loan(&borrower, &LOAN);
    assert_eq!(instance_ttl(&env, &fx.pool_id), TTL_EXTEND_TO);

    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    fx.pool.withdraw(&lender, &10_000);
    assert_eq!(instance_ttl(&env, &fx.pool_id), TTL_EXTEND_TO);
}

#[test]
fn lp_share_entries_are_renewed_by_writes_and_reads() {
    let env = Env::default();
    let fx = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&alice, &200_000);
    StellarAssetClient::new(&env, &fx.token_id).mint(&bob, &50_000);

    fx.pool.deposit(&alice, &100_000);
    fx.pool.deposit(&bob, &50_000);
    assert_eq!(shares_ttl(&env, &fx.pool_id, &alice), TTL_EXTEND_TO);

    // Alice's next write renews her entry only.
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    fx.pool.deposit(&alice, &100_000);
    assert_eq!(shares_ttl(&env, &fx.pool_id, &alice), TTL_EXTEND_TO);
    assert_eq!(
        shares_ttl(&env, &fx.pool_id, &bob),
        TTL_EXTEND_TO - 2 * DAY_IN_LEDGERS
    );

    // A read renews Bob's too: the `shares` view is a hot path for an LP.
    assert_eq!(fx.pool.shares(&bob), 50_000);
    assert_eq!(shares_ttl(&env, &fx.pool_id, &bob), TTL_EXTEND_TO);
}

#[test]
fn reading_a_missing_share_entry_creates_and_extends_nothing() {
    let env = Env::default();
    let fx = setup(&env);
    let stranger = Address::generate(&env);

    env.mock_auths(&[]);
    assert_eq!(fx.pool.shares(&stranger), 0);
    env.as_contract(&fx.pool_id, || {
        assert!(!env
            .storage()
            .persistent()
            .has(&DataKey::Shares(stranger.clone())));
    });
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
fn deposit_withdraw_and_flash_loan_publish_events() {
    let env = Env::default();
    let fx = setup(&env);
    let lp = Address::generate(&env);
    StellarAssetClient::new(&env, &fx.token_id).mint(&lp, &1_000);

    // No fees have accrued yet, so shares are priced 1:1.
    fx.pool.deposit(&lp, &1_000);
    assert_own_event(
        &env,
        &fx.pool_id,
        (symbol_short!("deposit"), lp.clone()),
        (1_000_i128, 1_000_i128).into_val(&env),
    );

    fx.pool.withdraw(&lp, &400);
    assert_own_event(
        &env,
        &fx.pool_id,
        (symbol_short!("withdraw"), lp),
        (400_i128, 400_i128).into_val(&env),
    );

    let borrower = register_borrower(&env, &fx, true);
    fx.pool.flash_loan(&borrower, &LOAN);
    assert_own_event(
        &env,
        &fx.pool_id,
        (symbol_short!("loan"), borrower),
        (LOAN, LOAN_FEE).into_val(&env),
    );
}

#[test]
fn deposit_share_minting_overflow_is_reported_as_an_error() {
    let env = Env::default();
    let ep = empty_pool(&env, FEE_BPS);
    let lp = Address::generate(&env);

    // Seed the pool with a large balance so the share price is 1:1, then
    // deposit an amount whose product with the existing share supply exceeds
    // i128::MAX. Plain multiplication would wrap (or panic in debug builds);
    // the checked path must surface the contract's Overflow error instead.
    let seed: i128 = 1_000_000_000_000_000_000; // 1e18
    let huge: i128 = i128::MAX / seed + 1;
    // The LP must hold `huge` too, so the transfer succeeds and the share
    // maths is what fails.
    StellarAssetClient::new(&env, &ep.token_id).mint(&lp, &(seed + huge));
    ep.pool.deposit(&lp, &seed);
    assert_eq!(ep.pool.total_shares(), seed);

    assert_eq!(
        ep.pool.try_deposit(&lp, &huge),
        Err(contract_err(Error::Overflow))
    );
    // The failed deposit left the pool untouched.
    assert_eq!(ep.pool.balance(), seed);
    assert_eq!(ep.pool.total_shares(), seed);
}
