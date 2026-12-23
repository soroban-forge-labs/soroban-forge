use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::{Address as _, Events as _, Ledger};
use soroban_sdk::IntoVal;
use soroban_sdk::{
    token::StellarAssetClient, token::TokenClient, Address, Env, Symbol, TryFromVal, Val, Vec,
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

/// Decode the last published event into (name, topic address, data values).
fn last_event(env: &Env) -> (Symbol, Address, Vec<Val>) {
    let events = all_events(&env);
    let (_contract, topics, data) = events.iter().last().unwrap();
    let name = Symbol::try_from_val(env, &topics.get(0).unwrap()).unwrap();
    let to = Address::try_from_val(env, &topics.get(1).unwrap()).unwrap();
    let data = Vec::<Val>::try_from_val(env, &data).unwrap();
    (name, to, data)
}

/// Assert the last published event has exactly the given topics and data.
fn assert_last_event(env: &Env, expected_name: &str, expected_to: &Address, expected_data: &[Val]) {
    let events = all_events(&env);
    let (contract, topics, data) = events.iter().last().unwrap();
    assert_eq!(topics.len(), 2, "event must have exactly two topics");
    assert_eq!(
        Symbol::try_from_val(env, &topics.get(0).unwrap()).unwrap(),
        Symbol::new(env, expected_name),
        "unexpected event name topic"
    );
    assert_eq!(
        Address::try_from_val(env, &topics.get(1).unwrap()).unwrap(),
        *expected_to,
        "unexpected event address topic"
    );
    let data = Vec::<Val>::try_from_val(env, &data).unwrap();
    // Val has no PartialEq; host Vecs compare their elements by value.
    let mut expected = Vec::<Val>::new(env);
    for value in expected_data {
        expected.push_back(*value);
    }
    assert_eq!(data, expected, "unexpected event data");
    let _ = contract;
}

/// A registered Stellar Asset Contract plus a client to mint with.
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

/// Register a pool over two fresh tokens, returning the pool client, the two
/// tokens (ordered as passed to the constructor), and a funded provider.
fn setup(env: &Env) -> (LiquidityPoolClient<'_>, Tok<'_>, Tok<'_>, Address) {
    env.mock_all_auths();
    let token_a = make_token(env);
    let token_b = make_token(env);
    let pool_id = env.register(
        LiquidityPool,
        (token_a.address.clone(), token_b.address.clone()),
    );
    let pool = LiquidityPoolClient::new(env, &pool_id);
    let provider = Address::generate(env);
    (pool, token_a, token_b, provider)
}

#[test]
fn deposit_adds_liquidity_and_mints_shares() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &4_000);

    // First deposit sets the price: 1000 A + 4000 B.
    let minted = pool.deposit(&alice, &1_000, &1_000, &4_000, &4_000);
    assert!(minted > 0);
    assert_eq!(pool.get_reserves(), (1_000, 4_000));
    assert_eq!(pool.shares(&alice), minted);
    assert_eq!(pool.total_shares(), minted);
    // Tokens actually moved into the pool.
    assert_eq!(token_a.client.balance(&alice), 0);
    assert_eq!(token_b.client.balance(&alice), 0);

    // A second provider deposits at the same 1:4 ratio.
    let bob = Address::generate(&env);
    token_a.admin.mint(&bob, &500);
    token_b.admin.mint(&bob, &2_000);
    let bob_shares = pool.deposit(&bob, &500, &500, &2_000, &2_000);
    assert!(bob_shares > 0);
    assert_eq!(pool.get_reserves(), (1_500, 6_000));
}

#[test]
fn swap_preserves_constant_product_invariant() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    let (ra0, rb0) = pool.get_reserves();
    let k_before = ra0 * rb0;

    // Trader buys 100 of token B with token A (buy_a = false).
    let trader = Address::generate(&env);
    token_a.admin.mint(&trader, &1_000);
    let spent = pool.swap(&trader, &false, &100, &1_000);

    let (ra1, rb1) = pool.get_reserves();
    let k_after = ra1 * rb1;

    // The core acceptance check: x*y=k holds and grows by the fee.
    assert!(
        k_after >= k_before,
        "invariant violated: {k_after} < {k_before}"
    );
    // Trader received exactly the requested output and paid the input in.
    assert_eq!(token_b.client.balance(&trader), 100);
    assert_eq!(rb1, rb0 - 100);
    assert_eq!(ra1, ra0 + spent);
    assert_eq!(token_a.client.balance(&trader), 1_000 - spent);
}

#[test]
fn withdraw_removes_liquidity_proportionally() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    let minted = pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    let (out_a, out_b) = pool.withdraw(&alice, &minted, &1, &1);
    assert_eq!(out_a, 1_000);
    assert_eq!(out_b, 1_000);
    assert_eq!(pool.total_shares(), 0);
    assert_eq!(pool.shares(&alice), 0);
    assert_eq!(pool.get_reserves(), (0, 0));
    // Alice got her tokens back.
    assert_eq!(token_a.client.balance(&alice), 1_000);
    assert_eq!(token_b.client.balance(&alice), 1_000);
}

#[test]
fn swap_then_withdraw_returns_fees_to_provider() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    let minted = pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    let trader = Address::generate(&env);
    token_a.admin.mint(&trader, &1_000);
    pool.swap(&trader, &false, &100, &1_000);

    // As the sole provider, Alice withdraws everything; her token A balance
    // now exceeds the original 1000 because the swap fed fees into reserve A.
    let (out_a, out_b) = pool.withdraw(&alice, &minted, &1, &1);
    assert!(
        out_a > 1_000,
        "provider should reclaim more A than deposited"
    );
    assert!(out_b < 1_000, "B reserve was drawn down by the swap");
}

#[test]
#[should_panic]
fn swap_exceeding_in_max_panics() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    let trader = Address::generate(&env);
    token_a.admin.mint(&trader, &1_000);
    // Buying 100 B costs ~112 A; cap the input at 1 to force a slippage panic.
    pool.swap(&trader, &false, &100, &1);
}

#[test]
#[should_panic]
fn withdraw_below_min_panics() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    let minted = pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    // Demand far more token A out than the pool can return.
    pool.withdraw(&alice, &minted, &10_000, &1);
}

#[test]
#[should_panic]
fn swap_past_deadline_panics() {
    use soroban_sdk::testutils::Ledger as _;
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    env.ledger().with_mut(|li| li.timestamp = 200);
    let trader = Address::generate(&env);
    token_a.admin.mint(&trader, &1_000);
    pool.swap_with_deadline(&trader, &false, &100, &1_000, &100);
}

#[test]
#[should_panic]
fn constructor_rejects_identical_tokens() {
    let env = Env::default();
    env.mock_all_auths();
    let token_a = make_token(&env);
    env.register(
        LiquidityPool,
        (token_a.address.clone(), token_a.address.clone()),
    );
}

#[test]
fn get_amount_in_quote_matches_actual_swap() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &2_000);
    token_b.admin.mint(&alice, &2_000);
    pool.deposit(&alice, &1_000, &1_000, &2_000, &2_000);

    // Quote: buying 300 units of token B should cost how much in token A?
    let quoted_in = pool.get_amount_in(&false, &300);
    assert!(quoted_in > 0);

    // Now actually perform the swap and verify the input matches.
    let trader = Address::generate(&env);
    token_a.admin.mint(&trader, &(quoted_in + 10)); // Give trader a little extra for safety
    let actual_in = pool.swap(&trader, &false, &300, &(quoted_in + 10));

    // The quote should match the actual input spent.
    assert_eq!(quoted_in, actual_in, "quote should match actual swap input");
    assert_eq!(token_b.client.balance(&trader), 300);
}

#[test]
fn get_amount_out_quote_matches_actual_swap() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &4_000);
    pool.deposit(&alice, &1_000, &1_000, &4_000, &4_000);

    // Quote: selling 200 units of token A gives how much token B?
    let quoted_out = pool.get_amount_out(&false, &200);
    assert!(quoted_out > 0);

    // Perform the swap to buy exactly that amount and verify it matches.
    let trader = Address::generate(&env);
    token_a.admin.mint(&trader, &1_000);
    let actual_in = pool.swap(&trader, &false, &quoted_out, &1_000);

    // Rounding means buying `quoted_out` never costs more than the 200 quoted.
    assert!(
        actual_in <= 200,
        "buying the quoted output should not cost more than the quoted input"
    );
    assert_eq!(token_b.client.balance(&trader), quoted_out);
}

#[test]
#[should_panic]
fn get_amount_in_with_zero_output_panics() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    pool.get_amount_in(&true, &0);
}

#[test]
#[should_panic]
fn get_amount_out_with_zero_input_panics() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &1_000);
    pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    pool.get_amount_out(&false, &0);
}

#[test]
fn instance_storage_outlives_the_default_ttl() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &1_000);
    token_b.admin.mint(&alice, &4_000);
    let minted = pool.deposit(&alice, &1_000, &1_000, &4_000, &4_000);

    // Past the default instance TTL (4096 ledgers), within the extended one.
    env.ledger().with_mut(|li| li.sequence_number += 50_000);

    let (out_a, out_b) = pool.withdraw(&alice, &(minted / 2), &1, &1);
    assert_eq!((out_a, out_b), (500, 2_000));
    assert_eq!(pool.get_reserves(), (500, 2_000));

    let ttl = env.as_contract(&pool.address, || env.storage().instance().get_ttl());
    assert!(
        ttl >= INSTANCE_TTL_THRESHOLD,
        "instance TTL was not extended: {}",
        ttl
    );
}

#[test]
fn deposit_publishes_exact_event() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &2_000);
    token_b.admin.mint(&alice, &2_000);

    let minted = pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);
    assert_last_event(
        &env,
        "deposit",
        &alice,
        &[
            1_000i128.into_val(&env),
            1_000i128.into_val(&env),
            minted.into_val(&env),
        ],
    );
}

#[test]
fn swap_publishes_exact_event() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &2_000);
    token_b.admin.mint(&alice, &2_000);
    pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    let spent = pool.swap(&alice, &false, &100, &1_000);
    assert_last_event(
        &env,
        "swap",
        &alice,
        &[
            false.into_val(&env),
            spent.into_val(&env),
            100i128.into_val(&env),
        ],
    );
}

#[test]
fn withdraw_publishes_exact_event() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &2_000);
    token_b.admin.mint(&alice, &2_000);
    let minted = pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);

    let (out_a, out_b) = pool.withdraw(&alice, &minted, &1, &1);
    assert_last_event(
        &env,
        "withdraw",
        &alice,
        &[
            minted.into_val(&env),
            out_a.into_val(&env),
            out_b.into_val(&env),
        ],
    );
}

#[test]
fn deposit_swap_withdraw_publish_contractevents() {
    let env = Env::default();
    let (pool, token_a, token_b, alice) = setup(&env);
    token_a.admin.mint(&alice, &2_000);
    token_b.admin.mint(&alice, &2_000);

    let minted = pool.deposit(&alice, &1_000, &1_000, &1_000, &1_000);
    let (name, to, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "deposit"));
    assert_eq!(to, alice);
    assert_eq!(
        i128::try_from_val(&env, &data.get(0).unwrap()).unwrap(),
        1_000
    );
    assert_eq!(
        i128::try_from_val(&env, &data.get(1).unwrap()).unwrap(),
        1_000
    );
    assert_eq!(
        i128::try_from_val(&env, &data.get(2).unwrap()).unwrap(),
        minted
    );

    let spent = pool.swap(&alice, &false, &100, &1_000);
    let (name, to, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "swap"));
    assert_eq!(to, alice);
    assert!(!bool::try_from_val(&env, &data.get(0).unwrap()).unwrap());
    assert_eq!(
        i128::try_from_val(&env, &data.get(1).unwrap()).unwrap(),
        spent
    );
    assert_eq!(
        i128::try_from_val(&env, &data.get(2).unwrap()).unwrap(),
        100
    );

    let (out_a, out_b) = pool.withdraw(&alice, &minted, &1, &1);
    let (name, to, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "withdraw"));
    assert_eq!(to, alice);
    assert_eq!(
        i128::try_from_val(&env, &data.get(0).unwrap()).unwrap(),
        minted
    );
    assert_eq!(
        i128::try_from_val(&env, &data.get(1).unwrap()).unwrap(),
        out_a
    );
    assert_eq!(
        i128::try_from_val(&env, &data.get(2).unwrap()).unwrap(),
        out_b
    );
}
