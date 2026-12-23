use super::*;
use soroban_sdk::testutils::{Address as _, Events as _, Ledger, MockAuth, MockAuthInvoke};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::{symbol_short, Address, Env, IntoVal, Symbol, TryFromVal};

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

/// Decode the last published event into (name, topic address, data).
fn last_event(env: &Env) -> (Symbol, Address, i128) {
    let events = all_events(&env);
    let (_contract, topics, data) = events.iter().last().unwrap();
    let name = Symbol::try_from_val(env, &topics.get(0).unwrap()).unwrap();
    let who = Address::try_from_val(env, &topics.get(1).unwrap()).unwrap();
    let data = i128::try_from_val(env, &data).unwrap();
    (name, who, data)
}

/// Assert the last published event has exactly the given topics and data.
fn assert_last_event(env: &Env, contract: &Address, name: &str, who: &Address, data: i128) {
    let events = all_events(&env);
    let (emitter, topics, payload) = events.iter().last().unwrap();
    assert_eq!(emitter, *contract);
    assert_eq!(topics.len(), 2);
    assert_eq!(
        Symbol::try_from_val(env, &topics.get(0).unwrap()).unwrap(),
        Symbol::new(env, name)
    );
    assert_eq!(
        Address::try_from_val(env, &topics.get(1).unwrap()).unwrap(),
        *who
    );
    assert_eq!(i128::try_from_val(env, &payload).unwrap(), data);
}

const START: u64 = 100;
const DEADLINE: u64 = 1_000;
const TARGET: i128 = 1_000;

struct Setup<'a> {
    campaign: CrowdfundContractClient<'a>,
    token: TokenClient<'a>,
    token_admin: StellarAssetClient<'a>,
    owner: Address,
}

fn setup(env: &Env) -> Setup<'_> {
    env.mock_all_auths();
    env.ledger().with_mut(|li| li.timestamp = START);

    let owner = Address::generate(env);
    let token_issuer = Address::generate(env);
    let sac = env.register_stellar_asset_contract_v2(token_issuer);
    let token_address = sac.address();

    let campaign_id = env.register(
        CrowdfundContract,
        (owner.clone(), token_address.clone(), TARGET, DEADLINE),
    );

    Setup {
        campaign: CrowdfundContractClient::new(env, &campaign_id),
        token: TokenClient::new(env, &token_address),
        token_admin: StellarAssetClient::new(env, &token_address),
        owner,
    }
}

fn advance_past_deadline(env: &Env) {
    env.ledger().with_mut(|li| li.timestamp = DEADLINE + 1);
}

#[test]
fn records_auth_for_pledge_claim_and_refund() {
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &TARGET);

    s.campaign.pledge(&backer, &TARGET);
    assert_eq!(env.auths()[0].0, backer);
    assert_eq!(
        env.auths()[0].1.function,
        soroban_sdk::testutils::AuthorizedFunction::Contract((
            s.campaign.address.clone(),
            symbol_short!("pledge"),
            (&backer, &TARGET).into_val(&env),
        ))
    );

    advance_past_deadline(&env);
    s.campaign.claim();
    assert_eq!(env.auths()[0].0, s.owner);
    assert_eq!(
        env.auths()[0].1.function,
        soroban_sdk::testutils::AuthorizedFunction::Contract((
            s.campaign.address.clone(),
            symbol_short!("claim"),
            ().into_val(&env),
        ))
    );

    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &100);
    s.campaign.pledge(&backer, &100);
    advance_past_deadline(&env);
    // refund is permissionless: it always pays the backer, so no auth is needed.
    s.campaign.refund(&backer);
    assert!(env.auths().is_empty());
}

#[test]
fn wrong_signer_cannot_pledge() {
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    let stranger = Address::generate(&env);
    s.token_admin.mint(&backer, &100);
    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &s.campaign.address,
            fn_name: "pledge",
            args: (&backer, 100_i128).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.campaign.try_pledge(&backer, &100).is_err());
}

#[test]
fn successful_campaign_owner_claims() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    s.token_admin.mint(&alice, &600);
    s.token_admin.mint(&bob, &500);

    s.campaign.pledge(&alice, &600);
    s.campaign.pledge(&bob, &500);
    assert_eq!(s.campaign.get_total_pledged(), 1_100);
    assert_eq!(s.campaign.get_pledge(&alice), 600);
    assert_eq!(s.token.balance(&alice), 0);

    advance_past_deadline(&env);
    s.campaign.claim();
    assert_eq!(s.token.balance(&s.owner), 1_100);
}

#[test]
fn failed_campaign_refunds_backers() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &300);

    s.campaign.pledge(&alice, &300);
    advance_past_deadline(&env);

    s.campaign.refund(&alice);
    assert_eq!(s.token.balance(&alice), 300);
    assert_eq!(s.campaign.get_pledge(&alice), 0);
    assert_eq!(s.campaign.get_total_pledged(), 0);
}

#[test]
#[should_panic]
fn pledge_after_deadline_panics() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &100);

    advance_past_deadline(&env);
    s.campaign.pledge(&alice, &100);
}

#[test]
#[should_panic]
fn claim_before_deadline_panics() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &TARGET);

    s.campaign.pledge(&alice, &TARGET);
    s.campaign.claim();
}

#[test]
#[should_panic]
fn refund_when_target_reached_panics() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &TARGET);

    s.campaign.pledge(&alice, &TARGET);
    advance_past_deadline(&env);
    s.campaign.refund(&alice);
}

#[test]
#[should_panic]
fn double_claim_panics() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &TARGET);

    s.campaign.pledge(&alice, &TARGET);
    advance_past_deadline(&env);
    s.campaign.claim();
    s.campaign.claim();
}

fn advance_ledgers(env: &Env, count: u32) {
    env.ledger().with_mut(|ledger| {
        ledger.sequence_number += count;
    });
}

fn instance_ttl(env: &Env, campaign: &Address) -> u32 {
    use soroban_sdk::testutils::storage::Instance as _;
    env.as_contract(campaign, || env.storage().instance().get_ttl())
}

fn pledge_ttl(env: &Env, campaign: &Address, backer: &Address) -> u32 {
    use soroban_sdk::testutils::storage::Persistent as _;
    env.as_contract(campaign, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Pledge(backer.clone()))
    })
}

#[test]
fn instance_and_pledges_survive_past_default_ttl() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &TARGET);
    let default_ttl = env.ledger().get().min_persistent_entry_ttl;
    // Inspect BEFORE advancing: recording-mode auto-restore cannot turn an
    // expired entry into a false passing lifetime assertion.
    assert!(instance_ttl(&env, &s.campaign.address) > default_ttl);
    s.campaign.pledge(&alice, &TARGET);
    assert!(pledge_ttl(&env, &s.campaign.address, &alice) > default_ttl);

    advance_ledgers(&env, default_ttl + 1);
    assert!(instance_ttl(&env, &s.campaign.address) > 0);
    assert!(pledge_ttl(&env, &s.campaign.address, &alice) > 0);
    assert_eq!(s.campaign.get_total_pledged(), TARGET);
    assert_eq!(s.campaign.get_pledge(&alice), TARGET);
    advance_past_deadline(&env);
    s.campaign.claim();
    assert_eq!(s.token.balance(&s.owner), TARGET);
}

#[test]
fn every_state_change_renews_the_instance() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &TARGET);
    assert_eq!(instance_ttl(&env, &s.campaign.address), TTL_EXTEND_TO);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    s.campaign.pledge(&alice, &TARGET);
    assert_eq!(instance_ttl(&env, &s.campaign.address), TTL_EXTEND_TO);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    advance_past_deadline(&env);
    s.campaign.claim();
    assert_eq!(instance_ttl(&env, &s.campaign.address), TTL_EXTEND_TO);
    assert_eq!(s.token.balance(&s.owner), TARGET);

    let refund_env = Env::default();
    let r = setup(&refund_env);
    let bob = Address::generate(&refund_env);
    r.token_admin.mint(&bob, &300);
    r.campaign.pledge(&bob, &300);
    advance_ledgers(&refund_env, 2 * DAY_IN_LEDGERS);
    advance_past_deadline(&refund_env);
    refund_env.mock_auths(&[]);
    r.campaign.refund(&bob);
    assert_eq!(
        instance_ttl(&refund_env, &r.campaign.address),
        TTL_EXTEND_TO
    );
    assert_eq!(r.token.balance(&bob), 300);
    assert_eq!(r.campaign.get_pledge(&bob), 0);
    refund_env.as_contract(&r.campaign.address, || {
        assert!(!refund_env
            .storage()
            .persistent()
            .has(&DataKey::Pledge(bob.clone())));
    });
}

#[test]
fn pledge_writes_and_hot_reads_renew_existing_entries() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    s.token_admin.mint(&alice, &300);
    s.token_admin.mint(&bob, &200);
    s.campaign.pledge(&alice, &100);
    s.campaign.pledge(&bob, &200);
    assert_eq!(pledge_ttl(&env, &s.campaign.address, &alice), TTL_EXTEND_TO);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    s.campaign.pledge(&alice, &200);
    assert_eq!(pledge_ttl(&env, &s.campaign.address, &alice), TTL_EXTEND_TO);
    // Alice's write must not reset another backer's amount or lifetime.
    assert_eq!(
        pledge_ttl(&env, &s.campaign.address, &bob),
        TTL_EXTEND_TO - 2 * DAY_IN_LEDGERS
    );
    assert_eq!(s.campaign.get_pledge(&bob), 200);
    assert_eq!(pledge_ttl(&env, &s.campaign.address, &bob), TTL_EXTEND_TO);
    advance_ledgers(&env, 2 * DAY_IN_LEDGERS);
    assert_eq!(s.campaign.get_pledge(&alice), 300);
    assert_eq!(pledge_ttl(&env, &s.campaign.address, &alice), TTL_EXTEND_TO);
    assert_eq!(s.campaign.get_total_pledged(), 500);
}

#[test]
fn missing_pledge_read_does_not_create_or_extend_an_entry() {
    let env = Env::default();
    let s = setup(&env);
    let stranger = Address::generate(&env);
    env.mock_auths(&[]);
    assert_eq!(s.campaign.get_pledge(&stranger), 0);
    env.as_contract(&s.campaign.address, || {
        assert!(!env.storage().persistent().has(&DataKey::Pledge(stranger)));
    });
}

#[test]
fn pledge_read_renews_at_threshold_but_not_above_it() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    s.token_admin.mint(&alice, &100);
    s.campaign.pledge(&alice, &100);
    advance_ledgers(&env, DAY_IN_LEDGERS - 1);
    assert_eq!(s.campaign.get_pledge(&alice), 100);
    assert_eq!(
        pledge_ttl(&env, &s.campaign.address, &alice),
        TTL_THRESHOLD + 1
    );
    advance_ledgers(&env, 1);
    assert_eq!(s.campaign.get_pledge(&alice), 100);
    assert_eq!(pledge_ttl(&env, &s.campaign.address, &alice), TTL_EXTEND_TO);
}

#[test]
fn refund_works_after_default_ttl_without_backer_authorization() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    s.token_admin.mint(&alice, &300);
    s.token_admin.mint(&bob, &200);
    s.campaign.pledge(&alice, &300);
    s.campaign.pledge(&bob, &200);
    let advance = env.ledger().get().min_persistent_entry_ttl + 1;
    assert!(pledge_ttl(&env, &s.campaign.address, &alice) > advance);
    assert!(pledge_ttl(&env, &s.campaign.address, &bob) > advance);
    advance_ledgers(&env, advance);
    advance_past_deadline(&env);
    env.mock_auths(&[]);
    s.campaign.refund(&alice);
    s.campaign.refund(&bob);
    assert_eq!(s.token.balance(&alice), 300);
    assert_eq!(s.token.balance(&bob), 200);
    assert_eq!(s.campaign.get_total_pledged(), 0);
    assert!(s.campaign.try_refund(&alice).is_err());
    assert_eq!(s.token.balance(&alice), 300);
}

#[test]
fn pledge_total_overflow_returns_error() {
    let env = Env::default();
    let s = setup(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    s.token_admin.mint(&alice, &i128::MAX);
    s.token_admin.mint(&bob, &1);

    s.campaign.pledge(&alice, &i128::MAX);
    assert_eq!(s.campaign.get_total_pledged(), i128::MAX);

    let result = s.campaign.try_pledge(&bob, &1);
    assert_eq!(
        result,
        Err(Ok(soroban_sdk::Error::from_contract_error(
            Error::Overflow as u32
        )))
    );
    assert_eq!(s.campaign.get_total_pledged(), i128::MAX);
    assert_eq!(s.campaign.get_pledge(&bob), 0);
}

#[test]
fn pledge_emits_exact_event() {
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &TARGET);

    s.campaign.pledge(&backer, &TARGET);

    assert_last_event(&env, &s.campaign.address, "pledge", &backer, TARGET);
    let (name, who, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "pledge"));
    assert_eq!(who, backer);
    assert_eq!(data, TARGET);
}

#[test]
fn claim_emits_exact_event() {
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &TARGET);
    s.campaign.pledge(&backer, &TARGET);

    advance_past_deadline(&env);
    s.campaign.claim();

    assert_last_event(&env, &s.campaign.address, "claim", &s.owner, TARGET);
    let (name, who, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "claim"));
    assert_eq!(who, s.owner);
    assert_eq!(data, TARGET);
}

#[test]
fn refund_emits_exact_event() {
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &100);
    s.campaign.pledge(&backer, &100);

    advance_past_deadline(&env);
    s.campaign.refund(&backer);

    assert_last_event(&env, &s.campaign.address, "refund", &backer, 100);
    let (name, who, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "refund"));
    assert_eq!(who, backer);
    assert_eq!(data, 100);
}

#[test]
fn pledge_claim_refund_publish_contractevents() {
    // Successful campaign: pledge then claim.
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &TARGET);
    s.campaign.pledge(&backer, &TARGET);
    assert_last_event(&env, &s.campaign.address, "pledge", &backer, TARGET);

    advance_past_deadline(&env);
    s.campaign.claim();
    assert_last_event(&env, &s.campaign.address, "claim", &s.owner, TARGET);

    // Failed campaign: pledge then refund.
    let env = Env::default();
    let s = setup(&env);
    let backer = Address::generate(&env);
    s.token_admin.mint(&backer, &100);
    s.campaign.pledge(&backer, &100);
    assert_last_event(&env, &s.campaign.address, "pledge", &backer, 100);
    advance_past_deadline(&env);
    s.campaign.refund(&backer);
    assert_last_event(&env, &s.campaign.address, "refund", &backer, 100);
}
