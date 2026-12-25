use super::*;
use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::{symbol_short, vec, Address, Env, IntoVal, Val, Vec};

const YES: bool = true;
const NO: bool = false;

/// Betting closes at this ledger timestamp. `Env::default()` starts at 0, so
/// this is always in the future when the market is deployed.
const CLOSE_TIME: u64 = 1_000;

/// How long the oracle has to resolve after betting closes.
const RESOLUTION_WINDOW: u64 = 100_000;

/// The resolution deadline used by `setup`.
const DEADLINE: u64 = CLOSE_TIME + RESOLUTION_WINDOW;

/// Generated `try_*` methods report contract errors as `soroban_sdk::Error`,
/// so convert ours before comparing.
fn err(e: Error) -> soroban_sdk::Error {
    soroban_sdk::Error::from(e)
}
struct Setup<'a> {
    market: PredictionMarketContractClient<'a>,
    token: TokenClient<'a>,
    token_admin: StellarAssetClient<'a>,
    oracle: Address,
    token_address: Address,
}

fn setup(env: &Env) -> Setup<'_> {
    setup_with_close_time(env, CLOSE_TIME)
}

fn setup_with_close_time(env: &Env, close_time: u64) -> Setup<'_> {
    setup_with_times(env, close_time, close_time + RESOLUTION_WINDOW)
}

fn setup_with_times(env: &Env, close_time: u64, deadline: u64) -> Setup<'_> {
    env.mock_all_auths();

    let oracle = Address::generate(env);
    let token_issuer = Address::generate(env);
    let sac = env.register_stellar_asset_contract_v2(token_issuer);
    let token_address = sac.address();

    let market_id = env.register(
        PredictionMarketContract,
        (oracle.clone(), token_address.clone(), close_time, deadline),
    );

    Setup {
        market: PredictionMarketContractClient::new(env, &market_id),
        token: TokenClient::new(env, &token_address),
        token_admin: StellarAssetClient::new(env, &token_address),
        oracle,
        token_address,
    }
}

fn set_time(env: &Env, timestamp: u64) {
    env.ledger().set_timestamp(timestamp);
}

/// Move the ledger to the close instant, so betting is closed and resolving
/// is open.
fn close_betting(env: &Env) {
    set_time(env, CLOSE_TIME);
}

/// Mint `amount` to a fresh address and stake it all on `outcome`.
fn staker(env: &Env, s: &Setup, outcome: bool, amount: i128) -> Address {
    let who = Address::generate(env);
    s.token_admin.mint(&who, &amount);
    s.market.stake(&who, &outcome, &amount);
    who
}

// --- constructor ---

#[test]
fn constructor_stores_oracle_token_and_close_time() {
    let env = Env::default();
    let s = setup(&env);

    assert_eq!(s.market.get_oracle(), s.oracle);
    assert_eq!(s.market.get_token(), s.token_address);
    assert_eq!(s.market.get_close_time(), CLOSE_TIME);
    assert_eq!(s.market.get_deadline(), DEADLINE);
    assert_eq!(s.market.get_outcome(), None);
}

#[test]
#[should_panic(expected = "Error(Contract, #7)")]
fn constructor_rejects_close_time_in_the_past() {
    let env = Env::default();
    set_time(&env, 500);
    setup_with_close_time(&env, 499);
}

#[test]
#[should_panic(expected = "Error(Contract, #7)")]
fn constructor_rejects_close_time_equal_to_now() {
    let env = Env::default();
    set_time(&env, 500);
    setup_with_close_time(&env, 500);
}

// --- staking window ---

#[test]

fn stake_escrows_tokens_and_records_position() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    let bob = staker(&env, &s, NO, 400);

    // The stake left the staker and is held by the market.
    assert_eq!(s.token.balance(&alice), 0);
    assert_eq!(s.token.balance(&bob), 0);
    assert_eq!(s.token.balance(&s.market.address), 1_000);

    // Positions and pools track each side separately.
    assert_eq!(s.market.get_stake(&alice, &YES), 600);
    assert_eq!(s.market.get_stake(&alice, &NO), 0);
    assert_eq!(s.market.get_pool(&YES), 600);
    assert_eq!(s.market.get_pool(&NO), 400);
    assert_eq!(s.market.get_total_pool(), 1_000);
}

#[test]
fn repeated_stakes_accumulate() {
    let env = Env::default();
    let s = setup(&env);

    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &500);
    s.market.stake(&alice, &YES, &200);
    s.market.stake(&alice, &YES, &300);

    assert_eq!(s.market.get_stake(&alice, &YES), 500);
    assert_eq!(s.market.get_pool(&YES), 500);
}

#[test]
fn stake_succeeds_one_second_before_close() {
    let env = Env::default();
    let s = setup(&env);
    set_time(&env, CLOSE_TIME - 1);

    let alice = staker(&env, &s, YES, 100);

    assert_eq!(s.market.get_stake(&alice, &YES), 100);
    assert_eq!(s.market.get_total_pool(), 100);
}

#[test]
fn stake_fails_at_the_close_instant() {
    let env = Env::default();
    let s = setup(&env);
    set_time(&env, CLOSE_TIME);

    let late = Address::generate(&env);
    s.token_admin.mint(&late, &100);

    assert_eq!(
        s.market.try_stake(&late, &YES, &100),
        Err(Ok(err(Error::BettingClosed)))
    );
    // The rejected stake moved no tokens and recorded nothing.
    assert_eq!(s.token.balance(&late), 100);
    assert_eq!(s.market.get_total_pool(), 0);
}

#[test]
fn stake_fails_after_the_close_time() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 100);
    set_time(&env, CLOSE_TIME + 3_600);

    let late = Address::generate(&env);
    s.token_admin.mint(&late, &100);

    assert_eq!(
        s.market.try_stake(&late, &NO, &100),
        Err(Ok(err(Error::BettingClosed)))
    );
    assert_eq!(s.market.get_pool(&NO), 0);
    assert_eq!(s.market.get_total_pool(), 100);
}

#[test]
fn zero_amount_stake_is_rejected() {
    let env = Env::default();
    let s = setup(&env);

    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &100);

    assert_eq!(
        s.market.try_stake(&alice, &YES, &0),
        Err(Ok(err(Error::InvalidAmount)))
    );
}

// --- resolving window ---

#[test]
fn resolve_fails_before_close() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 100);

    // Right at deploy time and one second before the close: both too early.
    assert_eq!(
        s.market.try_resolve(&s.oracle, &YES),
        Err(Ok(err(Error::BettingStillOpen)))
    );
    set_time(&env, CLOSE_TIME - 1);
    assert_eq!(
        s.market.try_resolve(&s.oracle, &YES),
        Err(Ok(err(Error::BettingStillOpen)))
    );
    assert_eq!(s.market.get_outcome(), None);
}

#[test]
fn resolve_succeeds_at_the_close_instant() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 100);
    close_betting(&env);

    assert_eq!(s.market.get_outcome(), None);
    s.market.resolve(&s.oracle, &YES);
    assert_eq!(s.market.get_outcome(), Some(YES));
}

#[test]
fn resolve_succeeds_after_the_close_time() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, NO, 100);
    set_time(&env, CLOSE_TIME + 10_000);

    s.market.resolve(&s.oracle, &NO);
    assert_eq!(s.market.get_outcome(), Some(NO));
}

#[test]
fn only_the_oracle_can_resolve() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 100);
    close_betting(&env);

    // A perfectly ordinary address, authorized but not the designated
    // oracle, must not be able to report an outcome, even once resolving
    // is open.
    let impostor = Address::generate(&env);
    assert_eq!(
        s.market.try_resolve(&impostor, &YES),
        Err(Ok(err(Error::NotOracle)))
    );
    assert_eq!(s.market.get_outcome(), None);
}

#[test]
fn resolve_twice_is_rejected() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 100);
    close_betting(&env);

    s.market.resolve(&s.oracle, &YES);
    assert_eq!(
        s.market.try_resolve(&s.oracle, &NO),
        Err(Ok(err(Error::AlreadyResolved)))
    );
    assert_eq!(s.market.get_outcome(), Some(YES));
}

#[test]
fn stake_after_resolution_is_rejected() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 100);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    let late = Address::generate(&env);
    s.token_admin.mint(&late, &100);
    assert_eq!(
        s.market.try_stake(&late, &NO, &100),
        Err(Ok(err(Error::AlreadyResolved)))
    );
}

// --- claims ---

#[test]

fn winners_split_the_pool_proportionally() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    let bob = staker(&env, &s, YES, 400);
    let carol = staker(&env, &s, NO, 500);
    assert_eq!(s.market.get_total_pool(), 1_500);

    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    // Each winner takes stake * total_pool / winning_pool:
    //   alice 600 * 1500 / 1000 = 900
    //   bob   400 * 1500 / 1000 = 600
    assert_eq!(s.market.claim(&alice), 900);
    assert_eq!(s.market.claim(&bob), 600);

    assert_eq!(s.token.balance(&alice), 900);
    assert_eq!(s.token.balance(&bob), 600);
    assert_eq!(s.token.balance(&carol), 0);

    // The losing side's stakes are exactly what funded the winners' profit,
    // and the market is left empty.
    assert_eq!(s.token.balance(&s.market.address), 0);
    assert!(s.market.has_claimed(&alice));
    assert!(s.market.has_claimed(&bob));
}

#[test]
fn double_claim_is_rejected() {
    let env = Env::default();

    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    staker(&env, &s, NO, 400);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    s.market.claim(&alice);
    assert_eq!(
        s.market.try_claim(&alice),
        Err(Ok(err(Error::AlreadyClaimed)))
    );
}

#[test]
fn loser_cannot_claim() {
    let env = Env::default();
    let s = setup(&env);

    staker(&env, &s, YES, 600);
    let bob = staker(&env, &s, NO, 400);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    assert_eq!(
        s.market.try_claim(&bob),
        Err(Ok(err(Error::NothingToClaim)))
    );
}

#[test]
fn claim_before_resolution_is_rejected() {
    let env = Env::default();
    let s = setup(&env);
    let alice = staker(&env, &s, YES, 600);

    assert_eq!(s.market.try_claim(&alice), Err(Ok(err(Error::NotResolved))));

    // Still unresolved after the close: closing alone pays nobody.
    close_betting(&env);
    assert_eq!(s.market.try_claim(&alice), Err(Ok(err(Error::NotResolved))));
}

// --- refund when nobody backed the winning outcome ---

#[test]
fn everyone_is_refunded_when_nobody_backed_the_winner() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, NO, 600);
    let bob = staker(&env, &s, NO, 400);
    assert_eq!(s.market.get_pool(&YES), 0);

    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    assert_eq!(s.market.claim(&alice), 600);
    assert_eq!(s.market.claim(&bob), 400);

    // Everyone has exactly their stake back and the market is empty.
    assert_eq!(s.token.balance(&alice), 600);
    assert_eq!(s.token.balance(&bob), 400);
    assert_eq!(s.token.balance(&s.market.address), 0);
    assert!(s.market.has_claimed(&alice));
    assert!(s.market.has_claimed(&bob));
}

#[test]
fn refund_works_when_the_empty_side_is_no() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 250);

    let bob = staker(&env, &s, YES, 750);

    close_betting(&env);
    s.market.resolve(&s.oracle, &NO);

    assert_eq!(s.market.claim(&alice), 250);
    assert_eq!(s.market.claim(&bob), 750);
    assert_eq!(s.token.balance(&s.market.address), 0);
}

#[test]
fn refund_covers_repeated_stakes() {
    let env = Env::default();
    let s = setup(&env);

    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &500);
    s.market.stake(&alice, &NO, &200);
    s.market.stake(&alice, &NO, &300);

    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    assert_eq!(s.market.claim(&alice), 500);
    assert_eq!(s.token.balance(&alice), 500);
}

#[test]
fn refund_cannot_be_claimed_twice() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, NO, 600);
    staker(&env, &s, NO, 400);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    s.market.claim(&alice);
    assert_eq!(
        s.market.try_claim(&alice),
        Err(Ok(err(Error::AlreadyClaimed)))
    );
    assert_eq!(s.token.balance(&s.market.address), 400);
}

#[test]
fn non_participant_gets_nothing_from_a_refund_market() {
    let env = Env::default();
    let s = setup(&env);

    staker(&env, &s, NO, 600);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    let outsider = Address::generate(&env);
    assert_eq!(
        s.market.try_claim(&outsider),
        Err(Ok(err(Error::NothingToClaim)))
    );
    assert_eq!(s.token.balance(&s.market.address), 600);
}

// --- resolution deadline and refunds for unresolved markets ---

#[test]
#[should_panic(expected = "Error(Contract, #10)")]
fn constructor_rejects_deadline_equal_to_close_time() {
    let env = Env::default();
    setup_with_times(&env, CLOSE_TIME, CLOSE_TIME);
}

#[test]
#[should_panic(expected = "Error(Contract, #10)")]
fn constructor_rejects_deadline_before_close_time() {
    let env = Env::default();
    setup_with_times(&env, CLOSE_TIME, CLOSE_TIME - 1);
}

#[test]
fn resolve_just_before_the_deadline_still_works() {
    let env = Env::default();
    let s = setup(&env);

    set_time(&env, DEADLINE - 1);
    s.market.resolve(&s.oracle, &YES);
    assert_eq!(s.market.get_outcome(), Some(YES));
}

#[test]
fn resolve_at_or_after_the_deadline_is_rejected() {
    let env = Env::default();
    let s = setup(&env);

    set_time(&env, DEADLINE);
    assert_eq!(
        s.market.try_resolve(&s.oracle, &YES),
        Err(Ok(err(Error::DeadlinePassed)))
    );
    set_time(&env, DEADLINE + 3_600);
    assert_eq!(
        s.market.try_resolve(&s.oracle, &YES),
        Err(Ok(err(Error::DeadlinePassed)))
    );
    assert_eq!(s.market.get_outcome(), None);
}

#[test]
fn unresolved_market_refunds_every_participant_after_the_deadline() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    let bob = staker(&env, &s, NO, 400);

    set_time(&env, DEADLINE);
    assert_eq!(s.market.refund(&alice), 600);
    assert_eq!(s.market.refund(&bob), 400);

    assert_eq!(s.token.balance(&alice), 600);
    assert_eq!(s.token.balance(&bob), 400);
    assert_eq!(s.token.balance(&s.market.address), 0);
    assert!(s.market.has_claimed(&alice));
}

#[test]
fn refund_returns_stakes_on_both_sides() {
    let env = Env::default();
    let s = setup(&env);

    let carol = Address::generate(&env);
    s.token_admin.mint(&carol, &1_000);
    s.market.stake(&carol, &YES, &300);
    s.market.stake(&carol, &NO, &700);

    set_time(&env, DEADLINE + 10_000);
    assert_eq!(s.market.refund(&carol), 1_000);
    assert_eq!(s.token.balance(&carol), 1_000);
}

#[test]
fn refund_before_the_deadline_is_rejected() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    assert_eq!(
        s.market.try_refund(&alice),
        Err(Ok(err(Error::DeadlineNotReached)))
    );
    set_time(&env, DEADLINE - 1);
    assert_eq!(
        s.market.try_refund(&alice),
        Err(Ok(err(Error::DeadlineNotReached)))
    );
    assert_eq!(s.token.balance(&s.market.address), 600);
}

#[test]
fn double_refund_is_rejected() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    set_time(&env, DEADLINE);
    s.market.refund(&alice);
    assert_eq!(
        s.market.try_refund(&alice),
        Err(Ok(err(Error::AlreadyClaimed)))
    );
    assert_eq!(s.token.balance(&alice), 600);
}

#[test]
fn refund_without_a_stake_is_rejected() {
    let env = Env::default();
    let s = setup(&env);

    staker(&env, &s, YES, 600);
    set_time(&env, DEADLINE);
    let outsider = Address::generate(&env);
    assert_eq!(
        s.market.try_refund(&outsider),
        Err(Ok(err(Error::NothingToClaim)))
    );
}

#[test]
fn refund_is_rejected_once_the_market_is_resolved() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    staker(&env, &s, NO, 400);
    close_betting(&env);
    s.market.resolve(&s.oracle, &NO);

    set_time(&env, DEADLINE);
    assert_eq!(
        s.market.try_refund(&alice),
        Err(Ok(err(Error::AlreadyResolved)))
    );
}

#[test]
fn claim_on_an_expired_unresolved_market_is_rejected() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    set_time(&env, DEADLINE);
    assert_eq!(s.market.try_claim(&alice), Err(Ok(err(Error::NotResolved))));
}

#[test]
fn winners_can_still_claim_after_the_deadline() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    staker(&env, &s, NO, 400);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    set_time(&env, DEADLINE + 10_000);
    assert_eq!(s.market.claim(&alice), 1_000);
}

#[test]
fn claim_with_large_stakes_does_not_overflow() {
    let env = Env::default();
    let s = setup(&env);

    // Each pool fits comfortably in an i128, but stake * total_pool does not:
    // 2^70 * 2^71 = 2^141 > i128::MAX. The payout must be computed with
    // checked arithmetic rather than wrapping or panicking.
    let big: i128 = 1_i128 << 70;
    let alice = staker(&env, &s, YES, big);
    let bob = staker(&env, &s, NO, big);

    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    // alice's stake is the whole winning pool, so she takes the entire pool
    // back: 2^70 * 2^71 / 2^70 = 2^71.
    assert_eq!(s.market.claim(&alice), big * 2);
    assert_eq!(s.token.balance(&alice), big * 2);
    assert_eq!(s.token.balance(&bob), 0);
    assert_eq!(s.token.balance(&s.market.address), 0);
}

// --- events ---

/// Assert that the market's only event from the last call has these topics
/// and data.
fn assert_market_event(env: &Env, s: &Setup, topics: impl IntoVal<Env, Vec<Val>>, data: Val) {
    let id = s.market.address.clone();
    let expected = (id.clone(), topics.into_val(env), data);
    assert_eq!(
        env.events().all().filter_by_contract(&id),
        vec![env, expected]
    );
}

#[test]
fn stake_publishes_contractevent() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    assert_market_event(
        &env,
        &s,
        (symbol_short!("stake"), alice.clone(), YES),
        600_i128.into_val(&env),
    );

    // The NO side publishes the same topic shape with the outcome flipped.
    let bob = staker(&env, &s, NO, 400);
    assert_market_event(
        &env,
        &s,
        (symbol_short!("stake"), bob.clone(), NO),
        400_i128.into_val(&env),
    );
}

#[test]
fn resolve_publishes_contractevent() {
    let env = Env::default();
    let s = setup(&env);
    staker(&env, &s, YES, 600);

    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);
    assert_market_event(
        &env,
        &s,
        (symbol_short!("resolve"), s.oracle.clone()),
        YES.into_val(&env),
    );
}

#[test]
fn claim_publishes_contractevent() {
    let env = Env::default();
    let s = setup(&env);

    let alice = staker(&env, &s, YES, 600);
    staker(&env, &s, NO, 400);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);

    s.market.claim(&alice);
    assert_market_event(
        &env,
        &s,
        (symbol_short!("claim"), alice.clone()),
        1_000_i128.into_val(&env),
    );
}

#[test]
fn refund_publishes_contractevent() {
    let env = Env::default();
    let s = setup(&env);
    let alice = staker(&env, &s, NO, 400);

    set_time(&env, DEADLINE);
    s.market.refund(&alice);
    assert_market_event(
        &env,
        &s,
        (symbol_short!("refund"), alice.clone()),
        400_i128.into_val(&env),
    );
}

fn advance_ledgers(env: &Env, count: u32) {
    env.ledger()
        .with_mut(|ledger| ledger.sequence_number += count);
}

fn instance_ttl(env: &Env, market: &Address) -> u32 {
    use soroban_sdk::testutils::storage::Instance as _;
    env.as_contract(market, || env.storage().instance().get_ttl())
}

fn entry_ttl(env: &Env, market: &Address, key: &DataKey) -> u32 {
    use soroban_sdk::testutils::storage::Persistent as _;
    env.as_contract(market, || env.storage().persistent().get_ttl(key))
}

#[test]
fn pending_and_resolved_market_survive_default_ttl() {
    let env = Env::default();
    let s = setup(&env);
    let alice = staker(&env, &s, YES, 600);
    staker(&env, &s, NO, 400);
    let default_ttl = env.ledger().get().min_persistent_entry_ttl;
    // Check before advancing: native SDK auto-restoration must not mask expiry.
    assert!(instance_ttl(&env, &s.market.address) > default_ttl);
    assert!(entry_ttl(&env, &s.market.address, &DataKey::Stake(alice.clone(), YES)) > default_ttl);
    advance_ledgers(&env, default_ttl + 1);
    assert_eq!(s.market.get_stake(&alice, &YES), 600);
    assert_eq!(s.market.get_total_pool(), 1_000);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);
    advance_ledgers(&env, default_ttl + 1);
    assert_eq!(s.market.get_outcome(), Some(YES));
    assert_eq!(s.market.claim(&alice), 1_000);
    assert_eq!(s.token.balance(&alice), 1_000);
    assert!(entry_ttl(&env, &s.market.address, &DataKey::Claimed(alice.clone())) > default_ttl);
    advance_ledgers(&env, default_ttl + 1);
    assert!(s.market.has_claimed(&alice));
    assert_eq!(
        s.market.try_claim(&alice),
        Err(Ok(err(Error::AlreadyClaimed)))
    );
}

#[test]
fn each_state_change_renews_instance_and_written_entries() {
    let env = Env::default();
    let s = setup(&env);
    assert_eq!(instance_ttl(&env, &s.market.address), TTL_EXTEND_TO);
    let alice = staker(&env, &s, YES, 100);
    s.token_admin.mint(&alice, &100);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    s.market.stake(&alice, &YES, &100);
    assert_eq!(instance_ttl(&env, &s.market.address), TTL_EXTEND_TO);
    assert_eq!(
        entry_ttl(&env, &s.market.address, &DataKey::Stake(alice.clone(), YES)),
        TTL_EXTEND_TO
    );
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);
    assert_eq!(instance_ttl(&env, &s.market.address), TTL_EXTEND_TO);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    assert_eq!(s.market.claim(&alice), 200);
    assert_eq!(instance_ttl(&env, &s.market.address), TTL_EXTEND_TO);
    assert_eq!(
        entry_ttl(&env, &s.market.address, &DataKey::Claimed(alice)),
        TTL_EXTEND_TO
    );
}

#[test]
fn expired_unresolved_market_refunds_after_default_ttl() {
    let env = Env::default();
    let s = setup(&env);
    let alice = staker(&env, &s, YES, 100);
    s.token_admin.mint(&alice, &50);
    s.market.stake(&alice, &NO, &50);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    set_time(&env, DEADLINE);
    assert_eq!(s.market.refund(&alice), 150);
    assert_eq!(instance_ttl(&env, &s.market.address), TTL_EXTEND_TO);
    assert_eq!(
        entry_ttl(&env, &s.market.address, &DataKey::Claimed(alice.clone())),
        TTL_EXTEND_TO
    );
    assert_eq!(s.token.balance(&alice), 150);
    assert_eq!(
        s.market.try_refund(&alice),
        Err(Ok(err(Error::AlreadyClaimed)))
    );
}

#[test]
fn hot_reads_renew_entries_without_creating_missing_entries() {
    let env = Env::default();
    let s = setup(&env);
    let alice = staker(&env, &s, YES, 100);
    let stranger = Address::generate(&env);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    assert_eq!(s.market.get_stake(&alice, &YES), 100);
    assert_eq!(
        entry_ttl(&env, &s.market.address, &DataKey::Stake(alice.clone(), YES)),
        TTL_EXTEND_TO
    );
    close_betting(&env);
    s.market.resolve(&s.oracle, &YES);
    s.market.claim(&alice);
    // Half a day is above the ordinary renewal threshold: the marker must
    // nevertheless track a stake extended later through its hot read.
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    assert!(s.market.has_claimed(&alice));
    advance_ledgers(&env, DAY_IN_LEDGERS / 2);
    assert_eq!(s.market.get_stake(&alice, &YES), 100);
    let marker_ttl = entry_ttl(&env, &s.market.address, &DataKey::Claimed(alice.clone()));
    let stake_ttl = entry_ttl(&env, &s.market.address, &DataKey::Stake(alice.clone(), YES));
    assert_eq!(marker_ttl, TTL_EXTEND_TO);
    assert!(marker_ttl >= stake_ttl);
    assert_eq!(
        s.market.try_claim(&alice),
        Err(Ok(err(Error::AlreadyClaimed)))
    );
    assert_eq!(s.market.get_stake(&stranger, &YES), 0);
    assert!(!s.market.has_claimed(&stranger));
    env.as_contract(&s.market.address, || {
        assert!(!env
            .storage()
            .persistent()
            .has(&DataKey::Stake(stranger.clone(), YES)));
        assert!(!env.storage().persistent().has(&DataKey::Claimed(stranger)));
    });
}
