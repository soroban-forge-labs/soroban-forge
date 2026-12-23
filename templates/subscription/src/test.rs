extern crate std;

use super::*;
use soroban_sdk::testutils::Address as _;
use soroban_sdk::testutils::AuthorizedFunction;
use soroban_sdk::testutils::Events as _;
use soroban_sdk::{
    symbol_short, testutils::Ledger, token::StellarAssetClient, token::TokenClient, Address, Env,
    IntoVal,
};

fn cerr(e: Error) -> soroban_sdk::Error {
    soroban_sdk::Error::from_contract_error(e as u32)
}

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

/// Amount charged per period.
const AMOUNT: i128 = 100;
/// Billing interval in seconds (30 days).
const INTERVAL: u64 = 2_592_000;
/// Ledger timestamp the tests start from.
const START_TS: u64 = 1_000_000;
/// Balance and allowance the subscriber starts with — five periods' worth.
const FUNDED: i128 = 500;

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

struct Fixture<'a> {
    contract: SubscriptionContractClient<'a>,
    token: Tok<'a>,
    merchant: Address,
    subscriber: Address,
}

/// A configured plan with a funded subscriber who has approved the contract
/// for five periods — the allowance is what makes the recurring pull possible.
fn setup(env: &Env) -> Fixture<'_> {
    env.mock_all_auths();
    env.ledger().with_mut(|li| li.timestamp = START_TS);

    let token = make_token(env);
    let merchant = Address::generate(env);
    let subscriber = Address::generate(env);
    token.admin.mint(&subscriber, &FUNDED);

    let contract_id = env.register(SubscriptionContract, ());
    let contract = SubscriptionContractClient::new(env, &contract_id);
    contract.initialize(&merchant, &token.address, &AMOUNT, &INTERVAL);

    token
        .client
        .approve(&subscriber, &contract_id, &FUNDED, &10_000);

    Fixture {
        contract,
        token,
        merchant,
        subscriber,
    }
}

#[test]
fn subscribing_charges_the_first_period() {
    let env = Env::default();
    let f = setup(&env);

    f.contract.subscribe(&f.subscriber);
    // Events cover only the latest top-level call, so count them now.
    let published = env
        .events()
        .all()
        .filter_by_contract(&f.contract.address)
        .events()
        .len();

    assert!(f.contract.is_active(&f.subscriber));
    assert_eq!(f.token.client.balance(&f.merchant), AMOUNT);
    assert_eq!(f.token.client.balance(&f.subscriber), FUNDED - AMOUNT);

    let sub = f.contract.subscription(&f.subscriber);
    assert_eq!(sub.charges, 1);
    assert_eq!(sub.next_charge, START_TS + INTERVAL);
    // The next period is not due yet.
    assert!(!f.contract.is_due(&f.subscriber));

    assert_eq!(published, 1);
}

#[test]
fn charges_once_the_interval_has_elapsed() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    env.ledger()
        .with_mut(|li| li.timestamp = START_TS + INTERVAL);
    assert!(f.contract.is_due(&f.subscriber));

    assert_eq!(f.contract.charge(&f.subscriber), AMOUNT);
    // Events cover only the latest top-level call, so count them now.
    let published = env
        .events()
        .all()
        .filter_by_contract(&f.contract.address)
        .events()
        .len();
    assert!(env.auths().iter().any(|(address, invocation)| {
        address == &f.merchant
            && invocation.function
                == AuthorizedFunction::Contract((
                    f.contract.address.clone(),
                    symbol_short!("charge"),
                    (&f.subscriber,).into_val(&env),
                ))
    }));
    assert_eq!(f.token.client.balance(&f.merchant), AMOUNT * 2);
    assert_eq!(f.token.client.balance(&f.subscriber), FUNDED - AMOUNT * 2);

    let sub = f.contract.subscription(&f.subscriber);
    assert_eq!(sub.charges, 2);
    assert_eq!(sub.next_charge, START_TS + INTERVAL * 2);
    assert!(!f.contract.is_due(&f.subscriber));

    // subscribe + charge events published so far.
    assert_eq!(published, 1);
}

#[test]
#[should_panic]
fn charging_before_the_interval_elapses_fails() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    // One second short of the due date.
    env.ledger()
        .with_mut(|li| li.timestamp = START_TS + INTERVAL - 1);
    f.contract.charge(&f.subscriber);
}

#[test]
#[should_panic]
fn charging_twice_in_the_same_period_fails() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    env.ledger()
        .with_mut(|li| li.timestamp = START_TS + INTERVAL);
    f.contract.charge(&f.subscriber);
    f.contract.charge(&f.subscriber);
}

#[test]
fn an_overdue_subscription_cannot_be_charged_twice_in_the_same_ledger() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    // The merchant is late: two and a half intervals have passed.
    let late_ts = START_TS + INTERVAL * 2 + INTERVAL / 2;
    env.ledger().with_mut(|li| li.timestamp = late_ts);

    // First charge succeeds and schedules the next charge a full interval from now.
    assert_eq!(f.contract.charge(&f.subscriber), AMOUNT);
    assert!(!f.contract.is_due(&f.subscriber));
    assert!(f.contract.try_charge(&f.subscriber).is_err());

    assert_eq!(f.token.client.balance(&f.merchant), AMOUNT * 2);
    assert_eq!(f.contract.subscription(&f.subscriber).charges, 2);
    assert_eq!(
        f.contract.subscription(&f.subscriber).next_charge,
        late_ts + INTERVAL
    );
}

#[test]
fn cancelling_deactivates_the_subscription() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    f.contract.cancel(&f.subscriber);
    // Events cover only the latest top-level call, so count them now.
    let published = env
        .events()
        .all()
        .filter_by_contract(&f.contract.address)
        .events()
        .len();

    assert!(!f.contract.is_active(&f.subscriber));
    // subscribe + cancel events published so far.
    assert_eq!(published, 1);
    // Even once the interval has elapsed, nothing is due any more.
    env.ledger()
        .with_mut(|li| li.timestamp = START_TS + INTERVAL);
    assert!(!f.contract.is_due(&f.subscriber));
    // Only the first period was ever paid.
    assert_eq!(f.token.client.balance(&f.merchant), AMOUNT);
}

#[test]
#[should_panic]
fn charging_a_cancelled_subscription_fails() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);
    f.contract.cancel(&f.subscriber);

    env.ledger()
        .with_mut(|li| li.timestamp = START_TS + INTERVAL);
    f.contract.charge(&f.subscriber);
}

#[test]
#[should_panic]
fn charging_a_stranger_fails() {
    let env = Env::default();
    let f = setup(&env);
    let stranger = Address::generate(&env);

    f.contract.charge(&stranger);
}

#[test]
#[should_panic]
fn initialize_twice_is_rejected() {
    let env = Env::default();
    let f = setup(&env);
    f.contract
        .initialize(&f.merchant, &f.token.address, &AMOUNT, &INTERVAL);
}

#[test]
fn an_attacker_cannot_reinitialize_to_become_the_merchant() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    let attacker = Address::generate(&env);
    let result = f
        .contract
        .try_initialize(&attacker, &f.token.address, &FUNDED, &1);
    assert!(result.is_err(), "re-initialization must fail");

    // Plan parameters are untouched...
    assert_eq!(f.contract.merchant(), f.merchant);
    assert_eq!(f.contract.amount(), AMOUNT);
    assert_eq!(f.contract.interval(), INTERVAL);

    // ...so the next charge still pays the real merchant one period's amount.
    env.ledger()
        .with_mut(|li| li.timestamp = START_TS + INTERVAL);
    f.contract.charge(&f.subscriber);
    assert_eq!(f.token.client.balance(&f.merchant), 2 * AMOUNT);
    assert_eq!(f.token.client.balance(&attacker), 0);
}

#[test]
fn initialize_rejects_an_interval_above_the_maximum() {
    let env = Env::default();
    env.mock_all_auths();
    let token = make_token(&env);
    let merchant = Address::generate(&env);

    let contract_id = env.register(SubscriptionContract, ());
    let contract = SubscriptionContractClient::new(&env, &contract_id);

    let result = contract.try_initialize(
        &merchant,
        &token.address,
        &AMOUNT,
        &(MAX_INTERVAL_SECONDS + 1),
    );
    assert_eq!(result, Err(Ok(cerr(Error::IntervalTooLarge))));

    // The maximum itself is accepted.
    contract.initialize(&merchant, &token.address, &AMOUNT, &MAX_INTERVAL_SECONDS);
    assert_eq!(contract.interval(), MAX_INTERVAL_SECONDS);
}

#[test]
fn subscribe_returns_an_error_when_next_charge_would_overflow() {
    let env = Env::default();
    let f = setup(&env);

    env.ledger()
        .with_mut(|li| li.timestamp = u64::MAX - INTERVAL + 1);

    let result = f.contract.try_subscribe(&f.subscriber);
    assert_eq!(result, Err(Ok(cerr(Error::TimestampOverflow))));
    assert!(!f.contract.is_active(&f.subscriber));
}

#[test]
fn charge_returns_an_error_when_next_charge_would_overflow() {
    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    env.ledger()
        .with_mut(|li| li.timestamp = u64::MAX - INTERVAL + 1);

    let result = f.contract.try_charge(&f.subscriber);
    assert_eq!(result, Err(Ok(cerr(Error::TimestampOverflow))));
    // The failed charge must not have moved any funds.
    assert_eq!(f.token.client.balance(&f.merchant), AMOUNT);
    assert_eq!(f.contract.subscription(&f.subscriber).charges, 1);
}

#[test]
fn storage_survives_past_the_default_ttl() {
    use soroban_sdk::testutils::storage::Instance as _;

    let env = Env::default();
    let f = setup(&env);
    f.contract.subscribe(&f.subscriber);

    let instance_ttl =
        || env.as_contract(&f.contract.address, || env.storage().instance().get_ttl());
    let default_ttl = env.ledger().get().min_persistent_entry_ttl;
    // Inspect before advancing so recording-mode auto-restore cannot mask an expired entry.
    assert!(instance_ttl() > default_ttl);

    env.ledger().with_mut(|li| {
        li.sequence_number += default_ttl + 1;
        li.timestamp = START_TS + INTERVAL;
    });

    assert_eq!(f.contract.merchant(), f.merchant);
    assert!(f.contract.is_due(&f.subscriber));
    assert_eq!(f.contract.charge(&f.subscriber), AMOUNT);
    assert_eq!(f.contract.subscription(&f.subscriber).charges, 2);
    assert!(instance_ttl() >= INSTANCE_TTL_THRESHOLD);

    f.contract.cancel(&f.subscriber);
    assert!(!f.contract.is_active(&f.subscriber));
}
