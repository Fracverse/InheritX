//! On-chain activation records for Business Succession plans (#1312).
//!
//! The plan itself (successors, allocations, conditions) contains personal
//! data and stays off-chain. What is recorded here is the owner's signed
//! commitment to one exact configuration: an opaque plan reference and the
//! SHA-256 of the configuration they reviewed. Recording it moves no assets.
//!
//! The public entry points are thin `#[contractimpl]` wrappers in `lib.rs`.

use soroban_sdk::{contracttype, symbol_short, Address, BytesN, Env};

use crate::{AuxKey, InheritanceContract, InheritanceError};

/// Same lifetime `extend_ttl` gives the entries of an inheritance plan.
const TTL_THRESHOLD: u32 = 518_400;
const TTL_EXTEND_TO: u32 = 535_680;

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BusinessPlanActivation {
    pub config_hash: BytesN<32>,
    pub activated_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BusinessPlanActivatedEvent {
    pub owner: Address,
    pub plan_ref: BytesN<32>,
    pub config_hash: BytesN<32>,
    pub activated_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BusinessPlanCancellation {
    pub cancelled_at: u64,
    pub reason_hash: BytesN<32>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BusinessPlanAmendment {
    pub version: u32,
    pub previous_config_hash: BytesN<32>,
    pub proposed_config_hash: BytesN<32>,
    pub applied_at: u64,
}

pub fn activate(
    env: &Env,
    owner: Address,
    plan_ref: BytesN<32>,
    config_hash: BytesN<32>,
) -> Result<(), InheritanceError> {
    owner.require_auth();
    InheritanceContract::check_not_paused(env)?;
    InheritanceContract::require_not_blacklisted(env, &owner)?;

    let zero = InheritanceContract::zero_hash(env);
    if plan_ref == zero || config_hash == zero {
        return Err(InheritanceError::MissingRequiredField);
    }

    // Keyed by owner as well as reference, so nobody can block an owner by
    // recording the reference of a plan that is not theirs.
    let key = AuxKey::Bpa(owner.clone(), plan_ref.clone());
    let storage = env.storage().persistent();
    if storage.has(&key) {
        return Err(InheritanceError::PlanAlreadyActivated);
    }

    let activated_at = env.ledger().timestamp();
    storage.set(
        &key,
        &BusinessPlanActivation {
            config_hash: config_hash.clone(),
            activated_at,
        },
    );
    storage.extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);

    env.events().publish(
        (symbol_short!("BIZPLAN"), symbol_short!("ACTIVATE")),
        BusinessPlanActivatedEvent {
            owner,
            plan_ref,
            config_hash,
            activated_at,
        },
    );
    Ok(())
}

pub fn get_activation(
    env: &Env,
    owner: Address,
    plan_ref: BytesN<32>,
) -> Option<BusinessPlanActivation> {
    env.storage()
        .persistent()
        .get(&AuxKey::Bpa(owner, plan_ref))
}

pub fn cancel(
    env: &Env,
    owner: Address,
    plan_ref: BytesN<32>,
    reason_hash: BytesN<32>,
) -> Result<(), InheritanceError> {
    owner.require_auth();
    InheritanceContract::check_not_paused(env)?;
    InheritanceContract::require_not_blacklisted(env, &owner)?;
    if env
        .storage()
        .persistent()
        .get::<AuxKey, BusinessPlanActivation>(&AuxKey::Bpa(owner.clone(), plan_ref.clone()))
        .is_none()
    {
        return Err(InheritanceError::PlanNotFound);
    }
    let key = AuxKey::Bpc(owner.clone(), plan_ref.clone());
    if env.storage().persistent().has(&key) {
        return Err(InheritanceError::PlanAlreadyDeactivated);
    }
    let record = BusinessPlanCancellation {
        cancelled_at: env.ledger().timestamp(),
        reason_hash,
    };
    env.storage().persistent().set(&key, &record);
    env.events()
        .publish((symbol_short!("BIZPLAN"), symbol_short!("CANCEL")), record);
    Ok(())
}

pub fn amend(
    env: &Env,
    owner: Address,
    plan_ref: BytesN<32>,
    version: u32,
    previous_config_hash: BytesN<32>,
    proposed_config_hash: BytesN<32>,
) -> Result<(), InheritanceError> {
    owner.require_auth();
    InheritanceContract::check_not_paused(env)?;
    InheritanceContract::require_not_blacklisted(env, &owner)?;
    if env
        .storage()
        .persistent()
        .get::<AuxKey, BusinessPlanActivation>(&AuxKey::Bpa(owner.clone(), plan_ref.clone()))
        .is_none()
    {
        return Err(InheritanceError::PlanNotFound);
    }
    if env
        .storage()
        .persistent()
        .has(&AuxKey::Bpc(owner.clone(), plan_ref.clone()))
    {
        return Err(InheritanceError::PlanAlreadyDeactivated);
    }
    if version == 0
        || previous_config_hash == InheritanceContract::zero_hash(env)
        || proposed_config_hash == InheritanceContract::zero_hash(env)
    {
        return Err(InheritanceError::MissingRequiredField);
    }
    let key = AuxKey::Bpm(owner, plan_ref, version);
    if env.storage().persistent().has(&key) {
        return Err(InheritanceError::PlanAlreadyActivated);
    }
    let record = BusinessPlanAmendment {
        version,
        previous_config_hash,
        proposed_config_hash,
        applied_at: env.ledger().timestamp(),
    };
    env.storage().persistent().set(&key, &record);
    env.events()
        .publish((symbol_short!("BIZPLAN"), symbol_short!("AMEND")), record);
    Ok(())
}

pub fn get_cancellation(
    env: &Env,
    owner: Address,
    plan_ref: BytesN<32>,
) -> Option<BusinessPlanCancellation> {
    env.storage()
        .persistent()
        .get(&AuxKey::Bpc(owner, plan_ref))
}

pub fn get_amendment(
    env: &Env,
    owner: Address,
    plan_ref: BytesN<32>,
    version: u32,
) -> Option<BusinessPlanAmendment> {
    env.storage()
        .persistent()
        .get(&AuxKey::Bpm(owner, plan_ref, version))
}
