use super::*;
use soroban_sdk::testutils::{
    Address as _, AuthorizedFunction, Events as _, MockAuth, MockAuthInvoke,
};
use soroban_sdk::xdr::{ScErrorCode, ScErrorType};
use soroban_sdk::{
    symbol_short, token::StellarAssetClient, token::TokenClient, Address, Env, IntoVal,
    InvokeError, Symbol, TryFromVal, Val, Vec,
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

fn contract_err(error: Error) -> Result<soroban_sdk::Error, InvokeError> {
    Ok(soroban_sdk::Error::from_contract_error(error as u32))
}

/// Decode the last published event into (name, party_a, party_b, data values).
fn last_event(env: &Env) -> (Symbol, Address, Address, Vec<Val>) {
    let events = all_events(&env);
    let (_contract, topics, data) = events.iter().last().unwrap();
    let name = Symbol::try_from_val(env, &topics.get(0).unwrap()).unwrap();
    let party_a = Address::try_from_val(env, &topics.get(1).unwrap()).unwrap();
    let party_b = Address::try_from_val(env, &topics.get(2).unwrap()).unwrap();
    let data = Vec::<Val>::try_from_val(env, &data).unwrap();
    (name, party_a, party_b, data)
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

fn setup(env: &Env) -> (AtomicSwapClient<'_>, Tok<'_>, Tok<'_>, Address, Address) {
    env.mock_all_auths();
    let token_a = make_token(env);
    let token_b = make_token(env);
    let swap_id = env.register(AtomicSwap, ());
    let swap = AtomicSwapClient::new(env, &swap_id);
    let alice = Address::generate(env);
    let bob = Address::generate(env);
    (swap, token_a, token_b, alice, bob)
}

#[test]
fn records_auth_for_both_swap_parties() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);
    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&bob, &500);

    swap.swap(&alice, &bob, &token_a.address, &token_b.address, &100, &50);

    let expected = AuthorizedFunction::Contract((
        swap.address.clone(),
        symbol_short!("swap"),
        (
            &alice,
            &bob,
            &token_a.address,
            &token_b.address,
            &100_i128,
            &50_i128,
        )
            .into_val(&env),
    ));
    assert!(env
        .auths()
        .iter()
        .any(|(who, invocation)| { who == &alice && invocation.function == expected.clone() }));
    assert!(env
        .auths()
        .iter()
        .any(|(who, invocation)| { who == &bob && invocation.function == expected }));
}

#[test]
fn wrong_signer_cannot_swap() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);
    let stranger = Address::generate(&env);
    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&bob, &500);
    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &swap.address,
            fn_name: "swap",
            args: (
                &alice,
                &bob,
                &token_a.address,
                &token_b.address,
                100_i128,
                50_i128,
            )
                .into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert_eq!(
        swap.try_swap(&alice, &bob, &token_a.address, &token_b.address, &100, &50),
        // soroban-sdk 26 reports a missing authorization as a Context error.
        Err(Ok(soroban_sdk::Error::from_type_and_code(
            ScErrorType::Context,
            ScErrorCode::InvalidAction,
        )))
    );
    assert_eq!(token_a.client.balance(&alice), 1000);
    assert_eq!(token_a.client.balance(&bob), 0);
    assert_eq!(token_b.client.balance(&bob), 500);
    assert_eq!(token_b.client.balance(&alice), 0);
}

#[test]
fn successful_two_party_swap() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);

    // Fund both parties.
    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&bob, &500);

    // Alice sends 100 of token_a to Bob; Bob sends 50 of token_b to Alice.
    swap.swap(&alice, &bob, &token_a.address, &token_b.address, &100, &50);

    // The swap publishes a single event with both parties as topics.
    let (name, party_a, party_b, data) = last_event(&env);
    assert_eq!(name, Symbol::new(&env, "swap"));
    assert_eq!(party_a, alice);
    assert_eq!(party_b, bob);
    assert_eq!(
        Address::try_from_val(&env, &data.get(0).unwrap()).unwrap(),
        token_a.address
    );
    assert_eq!(
        Address::try_from_val(&env, &data.get(1).unwrap()).unwrap(),
        token_b.address
    );
    assert_eq!(
        i128::try_from_val(&env, &data.get(2).unwrap()).unwrap(),
        100
    );
    assert_eq!(i128::try_from_val(&env, &data.get(3).unwrap()).unwrap(), 50);

    // Alice: 900 A, 50 B. Bob: 100 A, 450 B.
    assert_eq!(token_a.client.balance(&alice), 900);
    assert_eq!(token_b.client.balance(&alice), 50);
    assert_eq!(token_a.client.balance(&bob), 100);
    assert_eq!(token_b.client.balance(&bob), 450);
}

#[test]
fn swap_full_balances() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);

    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&bob, &2000);

    swap.swap(
        &alice,
        &bob,
        &token_a.address,
        &token_b.address,
        &1000,
        &2000,
    );

    assert_eq!(token_a.client.balance(&alice), 0);
    assert_eq!(token_b.client.balance(&alice), 2000);
    assert_eq!(token_a.client.balance(&bob), 1000);
    assert_eq!(token_b.client.balance(&bob), 0);
}

#[test]
fn swap_fails_with_insufficient_balance() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);

    token_a.admin.mint(&alice, &10);
    token_b.admin.mint(&bob, &500);

    // Alice only has 10 but tries to swap 100.
    assert!(swap
        .try_swap(&alice, &bob, &token_a.address, &token_b.address, &100, &50)
        .is_err());
    assert_eq!(token_a.client.balance(&alice), 10);
    assert_eq!(token_a.client.balance(&bob), 0);
    assert_eq!(token_b.client.balance(&bob), 500);
    assert_eq!(token_b.client.balance(&alice), 0);
}

#[test]
fn second_leg_failure_rolls_back_first_transfer() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);

    // Alice can cover leg 1 (100 of token_a), but Bob cannot cover leg 2 (50 of token_b).
    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&bob, &10);

    let res = swap.try_swap(&alice, &bob, &token_a.address, &token_b.address, &100, &50);
    assert!(res.is_err());

    // Leg 1 must be rolled back: neither party's balances may change.
    assert_eq!(token_a.client.balance(&alice), 1000);
    assert_eq!(token_a.client.balance(&bob), 0);
    assert_eq!(token_b.client.balance(&bob), 10);
    assert_eq!(token_b.client.balance(&alice), 0);
}

#[test]
fn swap_fails_with_zero_or_negative_amount() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, bob) = setup(&env);

    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&bob, &500);

    for (amount_a, amount_b) in [(0, 50), (100, 0), (-1, 50), (100, -1)] {
        assert_eq!(
            swap.try_swap(
                &alice,
                &bob,
                &token_a.address,
                &token_b.address,
                &amount_a,
                &amount_b,
            ),
            Err(contract_err(Error::InvalidAmount))
        );
    }

    assert_eq!(token_a.client.balance(&alice), 1000);
    assert_eq!(token_b.client.balance(&bob), 500);
}

#[test]
fn swap_fails_when_party_a_equals_party_b() {
    let env = Env::default();
    let (swap, token_a, token_b, alice, _bob) = setup(&env);

    token_a.admin.mint(&alice, &1000);
    token_b.admin.mint(&alice, &500);

    assert_eq!(
        swap.try_swap(
            &alice,
            &alice,
            &token_a.address,
            &token_b.address,
            &100,
            &50,
        ),
        Err(contract_err(Error::SameParty))
    );
    assert_eq!(token_a.client.balance(&alice), 1000);
    assert_eq!(token_b.client.balance(&alice), 500);
}

#[test]
fn swap_fails_when_token_a_equals_token_b() {
    let env = Env::default();
    let (swap, token_a, _token_b, alice, bob) = setup(&env);

    token_a.admin.mint(&alice, &1000);
    token_a.admin.mint(&bob, &500);

    assert_eq!(
        swap.try_swap(&alice, &bob, &token_a.address, &token_a.address, &100, &50,),
        Err(contract_err(Error::SameToken))
    );
    assert_eq!(token_a.client.balance(&alice), 1000);
    assert_eq!(token_a.client.balance(&bob), 500);
}
