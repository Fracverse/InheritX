//! Tests for the Business Succession plan activation record (#1312).

use super::{business_plan::BusinessPlanActivatedEvent, *};
use soroban_sdk::{
    testutils::{Address as _, Events, Ledger, MockAuth, MockAuthInvoke},
    TryFromVal,
};

const NOW: u64 = 1_800_000_000;

struct Fixture<'a> {
    env: Env,
    client: InheritanceContractClient<'a>,
    admin: Address,
    owner: Address,
    plan_ref: BytesN<32>,
    config_hash: BytesN<32>,
}

fn setup<'a>() -> Fixture<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|ledger| ledger.timestamp = NOW);
    let contract_id = env.register_contract(None, InheritanceContract);
    let client = InheritanceContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    client.initialize_admin(&admin);
    Fixture {
        owner: Address::generate(&env),
        plan_ref: BytesN::from_array(&env, &[1; 32]),
        config_hash: BytesN::from_array(&env, &[2; 32]),
        env,
        client,
        admin,
    }
}

#[test]
fn records_the_activation_and_emits_an_event() {
    let f = setup();
    assert_eq!(
        f.client.get_business_plan_activation(&f.owner, &f.plan_ref),
        None
    );

    f.client
        .activate_business_plan(&f.owner, &f.plan_ref, &f.config_hash);

    let (contract, topics, data) = f.env.events().all().last().unwrap();
    assert_eq!(contract, f.client.address);
    assert_eq!(
        topics,
        (symbol_short!("BIZPLAN"), symbol_short!("ACTIVATE")).into_val(&f.env)
    );
    assert_eq!(
        BusinessPlanActivatedEvent::try_from_val(&f.env, &data).unwrap(),
        BusinessPlanActivatedEvent {
            owner: f.owner.clone(),
            plan_ref: f.plan_ref.clone(),
            config_hash: f.config_hash.clone(),
            activated_at: NOW,
        }
    );
    assert_eq!(
        f.client.get_business_plan_activation(&f.owner, &f.plan_ref),
        Some(BusinessPlanActivation {
            config_hash: f.config_hash.clone(),
            activated_at: NOW,
        })
    );
}

#[test]
fn a_plan_cannot_be_activated_twice_even_with_another_configuration() {
    let f = setup();
    f.client
        .activate_business_plan(&f.owner, &f.plan_ref, &f.config_hash);
    let other = BytesN::from_array(&f.env, &[3; 32]);
    for hash in [&f.config_hash, &other] {
        assert_eq!(
            f.client
                .try_activate_business_plan(&f.owner, &f.plan_ref, hash),
            Err(Ok(InheritanceError::PlanAlreadyActivated))
        );
    }
    assert_eq!(
        f.client
            .get_business_plan_activation(&f.owner, &f.plan_ref)
            .unwrap()
            .config_hash,
        f.config_hash
    );
}

#[test]
fn another_wallet_cannot_block_or_alter_the_owners_activation() {
    let f = setup();
    let stranger = Address::generate(&f.env);
    let other = BytesN::from_array(&f.env, &[3; 32]);
    f.client
        .activate_business_plan(&stranger, &f.plan_ref, &other);
    assert_eq!(
        f.client.get_business_plan_activation(&f.owner, &f.plan_ref),
        None
    );
    f.client
        .activate_business_plan(&f.owner, &f.plan_ref, &f.config_hash);
}

#[test]
#[should_panic(expected = "Unauthorized function call for address")]
fn the_owner_must_authorize_the_activation() {
    let f = setup();
    let stranger = Address::generate(&f.env);
    // Only the stranger signs, for a call that names the owner.
    f.env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &f.client.address,
            fn_name: "activate_business_plan",
            args: (f.owner.clone(), f.plan_ref.clone(), f.config_hash.clone()).into_val(&f.env),
            sub_invokes: &[],
        },
    }]);
    f.client
        .activate_business_plan(&f.owner, &f.plan_ref, &f.config_hash);
}

#[test]
fn rejects_activation_while_paused_or_blacklisted() {
    let f = setup();
    f.client.pause(&f.admin);
    assert_eq!(
        f.client
            .try_activate_business_plan(&f.owner, &f.plan_ref, &f.config_hash),
        Err(Ok(InheritanceError::ContractPaused))
    );
    f.client.unpause(&f.admin);

    f.client.blacklist_address(&f.admin, &f.owner);
    assert_eq!(
        f.client
            .try_activate_business_plan(&f.owner, &f.plan_ref, &f.config_hash),
        Err(Ok(InheritanceError::Blk))
    );
    assert_eq!(
        f.client.get_business_plan_activation(&f.owner, &f.plan_ref),
        None
    );
}

#[test]
fn rejects_an_empty_reference_or_configuration_hash() {
    let f = setup();
    let zero = BytesN::from_array(&f.env, &[0; 32]);
    for (plan_ref, hash) in [(&zero, &f.config_hash), (&f.plan_ref, &zero)] {
        assert_eq!(
            f.client
                .try_activate_business_plan(&f.owner, plan_ref, hash),
            Err(Ok(InheritanceError::MissingRequiredField))
        );
    }
}
