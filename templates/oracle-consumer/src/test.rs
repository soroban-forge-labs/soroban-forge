use super::*;
use soroban_sdk::testutils::storage::Instance as _;
use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::{Address, Env, Symbol};

/// Reflector's types, written out again instead of imported from the contract:
/// if the contract's own copies drift from them, these tests fail.
mod reflector {
    use soroban_sdk::{contracttype, Address, Symbol};

    #[contracttype]
    #[derive(Clone)]
    pub enum Asset {
        Stellar(Address),
        Other(Symbol),
    }

    #[contracttype]
    #[derive(Clone)]
    pub struct PriceData {
        pub price: i128,
        pub timestamp: u64,
    }
}

/// A minimal mock oracle exposing the same `lastprice` shape as Reflector,
/// so the consumer contract can be exercised without a real deployed oracle.
#[contract]
pub struct MockOracle;

#[contractimpl]
impl MockOracle {
    pub fn set_price(env: Env, asset: reflector::Asset, price: i128, timestamp: u64) {
        env.storage()
            .instance()
            .set(&asset, &reflector::PriceData { price, timestamp });
    }

    pub fn lastprice(env: Env, asset: reflector::Asset) -> Option<reflector::PriceData> {
        env.storage().instance().get(&asset)
    }
}

fn setup(env: &Env) -> (OracleConsumerContractClient<'_>, Address, reflector::Asset) {
    // The mock price is stamped at 1_000_000; keep the ledger at that time so it is fresh.
    env.ledger().with_mut(|li| li.timestamp = 1_000_000);
    let oracle_id = env.register(MockOracle, ());
    let oracle = MockOracleClient::new(env, &oracle_id);
    let xlm = Symbol::new(env, "XLM");
    let asset = reflector::Asset::Other(xlm.clone());

    // 14 decimals, price = $0.12345678901234
    oracle.set_price(&asset, &12_345_678_901_234, &1_000_000);

    let admin = Address::generate(env);
    let consumer_id = env.register(
        OracleConsumerContract,
        (admin, oracle_id.clone(), xlm, 14_u32, 3_600_u64),
    );

    (
        OracleConsumerContractClient::new(env, &consumer_id),
        oracle_id,
        asset,
    )
}

#[test]
fn get_price_reads_the_mock_oracle() {
    let env = Env::default();
    let (consumer, _oracle_id, _asset) = setup(&env);

    assert_eq!(consumer.get_price(), 12_345_678_901_234);
}

#[test]
fn convert_scales_by_the_oracle_price() {
    let env = Env::default();
    let (consumer, _oracle_id, _asset) = setup(&env);

    // 1 unit (10^14 stroops-equivalent) converts to ~the raw price.
    let amount = 100_000_000_000_000; // 10^14
    let converted = consumer.convert(&amount);

    assert_eq!(converted, 12_345_678_901_234);
}

fn assert_contract_error<T>(
    result: Result<T, Result<soroban_sdk::Error, soroban_sdk::InvokeError>>,
    expected: Error,
) {
    assert!(matches!(
        result,
        Err(Ok(error)) if error == soroban_sdk::Error::from_contract_error(expected as u32)
    ));
}

#[test]
fn get_price_returns_price_unavailable_when_the_oracle_has_no_data() {
    let env = Env::default();
    let oracle_id = env.register(MockOracle, ());
    let asset = Symbol::new(&env, "XLM");
    // No `set_price` call — the oracle has no data for this asset.

    let admin = Address::generate(&env);
    let consumer_id = env.register(
        OracleConsumerContract,
        (admin, oracle_id, asset, 14_u32, 3_600_u64),
    );
    let consumer = OracleConsumerContractClient::new(&env, &consumer_id);

    assert_contract_error(consumer.try_get_price(), Error::PriceUnavailable);
}

#[test]
fn get_price_rejects_a_stale_price() {
    let env = Env::default();
    let (consumer, oracle_id, asset) = setup(&env);
    MockOracleClient::new(&env, &oracle_id).set_price(&asset, &12_345_678_901_234, &995_000);

    assert_contract_error(consumer.try_get_price(), Error::StalePrice);
}

#[test]
fn get_price_rejects_zero_and_negative_prices() {
    let env = Env::default();
    let (consumer, oracle_id, asset) = setup(&env);
    let oracle = MockOracleClient::new(&env, &oracle_id);

    oracle.set_price(&asset, &0, &1_000_000);
    assert_contract_error(consumer.try_get_price(), Error::InvalidPrice);

    oracle.set_price(&asset, &-1, &1_000_000);
    assert_contract_error(consumer.try_get_price(), Error::InvalidPrice);
}

#[test]
fn convert_returns_arithmetic_overflow_for_an_unrepresentable_product() {
    let env = Env::default();
    let (consumer, oracle_id, asset) = setup(&env);
    MockOracleClient::new(&env, &oracle_id).set_price(&asset, &i128::MAX, &1_000_000);

    assert_contract_error(consumer.try_convert(&2), Error::ArithmeticOverflow);
}

#[test]
fn storage_ttl_extended_on_deploy_and_past_default_ttl() {
    let env = Env::default();
    let (consumer, _oracle_id, _asset) = setup(&env);

    // Initial check: constructor extended instance TTL to 30 days (518,400 ledgers)
    env.as_contract(&consumer.address, || {
        assert_eq!(env.storage().instance().get_ttl(), INSTANCE_TTL);
    });

    // Advance ledger past default TTL (4095 ledgers) to 10,000 ledgers
    let current_ledger = env.ledger().sequence();
    env.ledger().set_sequence_number(current_ledger + 10_000);

    // Contract entries survive and get_price/convert still work past default TTL
    assert_eq!(consumer.get_price(), 12_345_678_901_234);
    assert_eq!(consumer.convert(&100_000_000_000_000), 12_345_678_901_234);

    // Advance ledger past extension threshold (more than 1 day in ledgers)
    let current_ledger = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(current_ledger + DAY_IN_LEDGERS + 10);

    // Verify remaining TTL dropped below threshold
    env.as_contract(&consumer.address, || {
        assert!(env.storage().instance().get_ttl() < INSTANCE_TTL_THRESHOLD);
    });

    // Calling get_price on hot path re-extends instance TTL back to 30 days
    assert_eq!(consumer.get_price(), 12_345_678_901_234);

    env.as_contract(&consumer.address, || {
        assert_eq!(env.storage().instance().get_ttl(), INSTANCE_TTL);
    });
}
