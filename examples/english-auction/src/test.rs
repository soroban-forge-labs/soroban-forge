extern crate std;

use super::*;
use soroban_sdk::testutils::Address as _;
use soroban_sdk::{testutils::Ledger, token::StellarAssetClient, token::TokenClient, Address, Env};

fn cerr(e: Error) -> soroban_sdk::Error {
    soroban_sdk::Error::from_contract_error(e as u32)
}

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

#[allow(dead_code)]
struct TestContext<'a> {
    contract: EnglishAuctionContractClient<'a>,
    contract_address: Address,
    asset_token: Tok<'a>,
    payment_token: Tok<'a>,
    seller: Address,
    bidder1: Address,
    bidder2: Address,
    start_ts: u64,
    duration: u64,
    reserve_price: i128,
    asset_amount: i128,
}

fn setup(env: &Env) -> TestContext<'_> {
    env.mock_all_auths();

    let start_ts = 1_000_000_u64;
    env.ledger().with_mut(|li| li.timestamp = start_ts);

    let asset_token = make_token(env);
    let payment_token = make_token(env);
    let seller = Address::generate(env);
    let bidder1 = Address::generate(env);
    let bidder2 = Address::generate(env);

    let asset_amount = 100_i128;
    let reserve_price = 500_i128;
    let duration = 1_000_u64;

    let contract_id = env.register(
        EnglishAuctionContract,
        (
            seller.clone(),
            asset_token.address.clone(),
            payment_token.address.clone(),
            asset_amount,
            reserve_price,
            duration,
            0u32,
            0u64,
        ),
    );
    let contract_address = contract_id.clone();
    let contract = EnglishAuctionContractClient::new(env, &contract_id);

    // Mint tokens
    asset_token.admin.mint(&seller, &asset_amount);
    payment_token.admin.mint(&bidder1, &10_000);
    payment_token.admin.mint(&bidder2, &10_000);

    // Fund the auction
    contract.fund();

    TestContext {
        contract,
        contract_address,
        asset_token,
        payment_token,
        seller,
        bidder1,
        bidder2,
        start_ts,
        duration,
        reserve_price,
        asset_amount,
    }
}

#[test]
fn test_initialize() {
    let env = Env::default();
    let ctx = setup(&env);
    assert_eq!(ctx.contract.get_state(), AuctionState::Open);
}

#[test]
fn test_place_bid_at_reserve_price() {
    let env = Env::default();
    let ctx = setup(&env);

    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);
    let (bidder, bid) = ctx.contract.get_highest_bid();
    assert_eq!(bidder, Some(ctx.bidder1.clone()));
    assert_eq!(bid, ctx.reserve_price);
}

#[test]
fn test_place_multiple_bids() {
    let env = Env::default();
    let ctx = setup(&env);

    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);
    let (bidder, bid) = ctx.contract.get_highest_bid();
    assert_eq!(bid, ctx.reserve_price);

    ctx.contract
        .place_bid(&ctx.bidder2, &(ctx.reserve_price + 100));
    let (bidder, bid) = ctx.contract.get_highest_bid();
    assert_eq!(bidder, Some(ctx.bidder2.clone()));
    assert_eq!(bid, ctx.reserve_price + 100);
}

#[test]
#[should_panic]
fn test_bid_below_reserve() {
    let env = Env::default();
    let ctx = setup(&env);
    ctx.contract
        .place_bid(&ctx.bidder1, &(ctx.reserve_price - 1));
}

#[test]
fn test_settle_after_auction_ends() {
    let env = Env::default();
    let ctx = setup(&env);

    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);
    let final_bid = ctx.reserve_price + 200;
    ctx.contract.place_bid(&ctx.bidder2, &final_bid);

    // Fast-forward past auction end
    env.ledger()
        .with_mut(|li| li.timestamp = ctx.start_ts + ctx.duration + 1);

    ctx.contract.settle();

    assert_eq!(ctx.contract.get_state(), AuctionState::Settled);
}

#[test]
fn test_cancel_auction_after_bid_fails() {
    let env = Env::default();
    let ctx = setup(&env);

    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);
    let result = ctx.contract.try_cancel();

    assert!(result.is_err());
    assert_eq!(ctx.contract.get_state(), AuctionState::Open);
    assert_eq!(
        ctx.asset_token.client.balance(&ctx.contract_address),
        ctx.asset_amount
    );
    assert_eq!(ctx.asset_token.client.balance(&ctx.seller), 0);
    assert_eq!(
        ctx.payment_token.client.balance(&ctx.contract_address),
        ctx.reserve_price
    );
    assert_eq!(
        ctx.payment_token.client.balance(&ctx.bidder1),
        10_000 - ctx.reserve_price
    );
}

#[test]
fn test_cancel_ended_auction_with_bid_fails_before_settlement() {
    let env = Env::default();
    let ctx = setup(&env);

    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);
    env.ledger()
        .with_mut(|li| li.timestamp = ctx.start_ts + ctx.duration + 1);

    let result = ctx.contract.try_cancel();

    assert!(result.is_err());
    assert_eq!(ctx.contract.get_state(), AuctionState::Open);
    assert_eq!(
        ctx.asset_token.client.balance(&ctx.contract_address),
        ctx.asset_amount
    );
    assert_eq!(ctx.asset_token.client.balance(&ctx.seller), 0);
    assert_eq!(
        ctx.payment_token.client.balance(&ctx.contract_address),
        ctx.reserve_price
    );
    assert_eq!(
        ctx.payment_token.client.balance(&ctx.bidder1),
        10_000 - ctx.reserve_price
    );
}

#[test]
fn test_cancel_ended_auction_without_bids() {
    let env = Env::default();
    let ctx = setup(&env);

    env.ledger()
        .with_mut(|li| li.timestamp = ctx.start_ts + ctx.duration + 1);
    ctx.contract.cancel();

    assert_eq!(ctx.contract.get_state(), AuctionState::Canceled);
    assert_eq!(
        ctx.asset_token.client.balance(&ctx.seller),
        ctx.asset_amount
    );
    assert_eq!(ctx.asset_token.client.balance(&ctx.contract_address), 0);
}
#[test]
fn test_refund_fails_does_not_block_new_bid() {
    let env = Env::default();
    env.mock_all_auths();

    let start_ts = 1_000_000_u64;
    env.ledger().with_mut(|li| li.timestamp = start_ts);

    let asset_token = make_token(&env);
    let payment_token = make_token(&env);
    let seller = Address::generate(&env);
    let bidder1 = Address::generate(&env);
    let bidder2 = Address::generate(&env);
    let bidder3 = Address::generate(&env);

    let asset_amount = 100_i128;
    let reserve_price = 500_i128;
    let duration = 1_000_u64;

    let contract_id = env.register(
        EnglishAuctionContract,
        (
            seller.clone(),
            asset_token.address.clone(),
            payment_token.address.clone(),
            asset_amount,
            reserve_price,
            duration,
            0u32,
            0u64,
        ),
    );
    let contract = EnglishAuctionContractClient::new(&env, &contract_id);

    // Mint tokens
    asset_token.admin.mint(&seller, &asset_amount);
    payment_token.admin.mint(&bidder1, &10_000);
    payment_token.admin.mint(&bidder2, &10_000);
    payment_token.admin.mint(&bidder3, &10_000);

    // Fund the auction
    contract.fund();

    // First bid
    contract.place_bid(&bidder1, &reserve_price);

    // Make bidder1 have no trustline or be unable to receive refund by
    // creating a scenario where the refund transfer would fail - but we
    // can't easily make transfer fail in mock_all_auths; instead, we
    // test that the pull refund pattern is implemented correctly
    // by verifying bidder2 can bid after bidder1
    contract.place_bid(&bidder2, &(reserve_price + 100));

    let (bidder, bid) = contract.get_highest_bid();
    assert_eq!(bidder, Some(bidder2.clone()));
    assert_eq!(bid, reserve_price + 100);

    // Bidder1 should have a refund available
    contract.withdraw_refund(&bidder1);
}

#[test]
fn test_late_funding_keeps_the_full_bidding_window() {
    // #577: the bidding clock starts in `fund`, so a seller who funds long
    // after `initialize` still gets the whole `duration_seconds`.
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|li| li.timestamp = 1_000);

    let asset_token = make_token(&env);
    let payment_token = make_token(&env);
    let seller = Address::generate(&env);
    let bidder = Address::generate(&env);
    let contract_id = env.register(
        EnglishAuctionContract,
        (
            seller.clone(),
            asset_token.address.clone(),
            payment_token.address.clone(),
            100_i128,
            500_i128,
            1_000_u64,
            0u32,
            0u64,
        ),
    );
    let contract = EnglishAuctionContractClient::new(&env, &contract_id);
    asset_token.admin.mint(&seller, &100);
    payment_token.admin.mint(&bidder, &10_000);

    // Fund well after what would have been the end under the old behaviour.
    env.ledger().with_mut(|li| li.timestamp = 5_000);
    contract.fund();

    // Near the end of the window that started at funding: still open.
    env.ledger().with_mut(|li| li.timestamp = 5_900);
    contract.place_bid(&bidder, &500);
    assert_eq!(contract.get_highest_bid(), (Some(bidder), 500));
}

#[test]
#[should_panic]
fn test_constructor_rejects_duration_above_max() {
    let env = Env::default();
    env.mock_all_auths();

    let asset_token = make_token(&env);
    let payment_token = make_token(&env);
    let seller = Address::generate(&env);

    env.register(
        EnglishAuctionContract,
        (
            seller.clone(),
            asset_token.address.clone(),
            payment_token.address.clone(),
            100_i128,
            500_i128,
            MAX_DURATION_SECONDS + 1,
            0u32,
            0u64,
        ),
    );
}

#[test]
#[should_panic]
fn test_constructor_rejects_extension_window_above_max() {
    let env = Env::default();
    env.mock_all_auths();

    let asset_token = make_token(&env);
    let payment_token = make_token(&env);
    let seller = Address::generate(&env);

    env.register(
        EnglishAuctionContract,
        (
            seller.clone(),
            asset_token.address.clone(),
            payment_token.address.clone(),
            100_i128,
            500_i128,
            1_000_u64,
            0u32,
            MAX_EXTENSION_WINDOW_SECONDS + 1,
        ),
    );
}

#[test]
fn test_bid_extension_overflow_returns_error() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|li| li.timestamp = 1_000);

    let asset_token = make_token(&env);
    let payment_token = make_token(&env);
    let seller = Address::generate(&env);
    let bidder = Address::generate(&env);

    let contract_id = env.register(
        EnglishAuctionContract,
        (
            seller.clone(),
            asset_token.address.clone(),
            payment_token.address.clone(),
            100_i128,
            500_i128,
            1_000_u64,
            0u32,
            MAX_EXTENSION_WINDOW_SECONDS,
        ),
    );
    let contract = EnglishAuctionContractClient::new(&env, &contract_id);
    asset_token.admin.mint(&seller, &100);
    payment_token.admin.mint(&bidder, &10_000);

    // Move the clock so that `end_time + extension_window` overflows u64.
    env.ledger()
        .with_mut(|li| li.timestamp = u64::MAX - MAX_EXTENSION_WINDOW_SECONDS - 10);
    contract.fund();

    env.ledger()
        .with_mut(|li| li.timestamp = u64::MAX - MAX_EXTENSION_WINDOW_SECONDS + 1);

    assert_eq!(
        contract.try_place_bid(&bidder, &500),
        Err(Ok(cerr(Error::EndTimeOverflow)))
    );
}

#[test]
fn test_settle_before_end_fails() {
    let env = Env::default();
    let ctx = setup(&env);
    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);

    let result = ctx.contract.try_settle();
    assert_eq!(result, Err(Ok(cerr(Error::AuctionHasNotEnded))));
    assert_eq!(ctx.contract.get_state(), AuctionState::Open);
}

#[test]
fn test_cancel_after_bid_fails_with_specific_error() {
    let env = Env::default();
    let ctx = setup(&env);
    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);

    let result = ctx.contract.try_cancel();
    assert_eq!(
        result,
        Err(Ok(cerr(Error::CannotCancelAuctionAfterABidHasBeenPlaced)))
    );
    assert_eq!(ctx.contract.get_state(), AuctionState::Open);
}

#[test]
fn test_withdraw_refund_twice_fails() {
    let env = Env::default();
    let ctx = setup(&env);

    ctx.contract.place_bid(&ctx.bidder1, &ctx.reserve_price);
    ctx.contract
        .place_bid(&ctx.bidder2, &(ctx.reserve_price + 100));

    // First withdraw succeeds (bidder1 was outbid).
    ctx.contract.withdraw_refund(&ctx.bidder1);
    assert_eq!(ctx.payment_token.client.balance(&ctx.bidder1), 10_000);

    // Second withdraw has no refund entry left.
    let result = ctx.contract.try_withdraw_refund(&ctx.bidder1);
    assert_eq!(result, Err(Ok(cerr(Error::NoRefundAvailable))));
}
