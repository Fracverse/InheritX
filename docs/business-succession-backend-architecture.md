# Business Succession Backend Architecture (BE-BS-01)

This document defines the backend foundation for **InheritX Business Succession** across domain architecture, API modules, service boundaries, ownership and authorization rules, PostgreSQL schema relationships, Soroban integration boundaries, event/transaction processing patterns, and deterministic state transitions.

The design aligns with existing InheritX conventions (`axum`, `sqlx` + PostgreSQL, Ed25519/SEP-53 wallet-signature authentication, `StellarSubmitClient`, `InactivityWatchdogService`, `WebhookDispatcherService`, and `execution_status`).

---

## 1. Domain Architecture & Multi-Tenant Model

The Business Succession backend is organized into six cohesive bounded contexts coordinated by `backend/src/business_succession/`:

```mermaid
flowchart TD
    Client["Frontend DApp / Wallet (SEP-53 / Ed25519)"]
    AuthMW["signature_auth_middleware (auth.rs)"]
    Router["Axum Router (api.rs)"]

    subgraph BusinessSuccession["Business Succession Coordinator (business_succession/)"]
        Authz["AuthorizationPolicy & RBAC (authz.rs)"]
        ProfileSvc["BusinessProfileService (business_access.rs)"]
        AssetSvc["AssetCoordinationService (business_assets.rs)"]
        SuccessorSvc["SuccessorService"]
        PlanSvc["SuccessionPlanService"]
        ApprovalSvc["ApprovalService"]
        ExecSvc["ExecutionTrackingService (execution_status.rs)"]
    end

    subgraph Persistence["PostgreSQL (Off-Chain State)"]
        DBCore["businesses, business_collaborators, business_assets"]
        DBPlans["business_succession_drafts, business_succession_plans, successors, approvals"]
        DBTx["business_succession_transactions, business_succession_events (Outbox)"]
    end

    subgraph AsyncLayer["Background Workers & Fan-Out"]
        Watchdog["InactivityWatchdogService"]
        OutboxWorker["Outbox / WebhookDispatcherService"]
        WS["WebSocket Broadcaster (ws.rs)"]
    end

    subgraph OnChain["Stellar / Soroban Boundary"]
        Adapter["StellarSorobanAdapter (soroban.rs)"]
        Submit["StellarSubmitClient (stellar_submit.rs)"]
        Contract["Soroban Inheritance Contract"]
    end

    Client --> AuthMW --> Router --> Authz
    Authz --> ProfileSvc & AssetSvc & SuccessorSvc & PlanSvc & ApprovalSvc & ExecSvc
    ProfileSvc & AssetSvc --> DBCore
    SuccessorSvc & PlanSvc & ApprovalSvc --> DBPlans
    PlanSvc & ApprovalSvc & ExecSvc --> DBTx
    ExecSvc --> Adapter --> Submit --> Contract
    DBTx --> OutboxWorker --> WS
    Watchdog --> Submit
```

### Multi-Business and Multi-Plan Support

- A single Stellar wallet may belong to **multiple businesses** with distinct roles per business (e.g., `owner` of Business A, `editor` of Business B) via `business_collaborators`.
- A single business may maintain **multiple independent succession plans** (`business_succession_plans` is 1:N with `businesses`), each with its own asset subset, successor allocations, trigger condition, and approval quorum.
- Assets already bound to a non-terminal plan are protected from double-assignment and premature removal (`business_asset_plans` + `SuccessionPlanStatus::blocks_asset_removal`).

---

## 2. API Modules & Service Boundaries

| Bounded Context | Backend Module(s) | Primary Endpoints | Responsibilities |
| --- | --- | --- | --- |
| **Business Profiles & Access** | `business_access.rs`, `business_succession/profiles.rs`, `business_succession/mod.rs` | `GET/POST /api/businesses`, `GET/PUT/PATCH/DELETE /api/businesses/{id}`, `GET/POST /api/business-profiles`, `GET/PUT/PATCH/DELETE /api/business-profiles/{id}`, `GET /api/business-access`, `/api/businesses/{id}/collaborators/*` | Register businesses, paginated listing, retrieve/update profiles with field-level validation, eligible archive (soft-delete), manage collaborators, record access audit history. |
| **Ownership Verification** | `business_succession/verification.rs` | `GET /api/businesses/{id}/verification`, `POST /api/businesses/{id}/verification/submit`, `GET /api/admin/business-verifications`, `GET /api/admin/business-verifications/{id}`, `POST /api/admin/business-verifications/{id}/review` | Accept ownership verification submissions and evidence, enforce reviewer-only approval/rejection/additional-document requests with reasons and timestamps, maintain append-only verification history. |
| **Asset Registry & Evidence** | `business_assets.rs`, `business_succession/services.rs` | `GET/POST /api/businesses/{business_id}/assets`, `GET/PUT/DELETE /api/business-assets/{id}`, `/documents/*` | Track on-chain and off-chain business assets, validate supporting documents (PDF/JPEG/PNG magic bytes), guard soft-deletion when assigned to active plans. |
| **Plan Drafts & Configuration** | `api.rs`, `business_succession/mod.rs`, `business_succession/services.rs` | `GET/PUT/DELETE /api/businesses/{business_id}/succession-draft`, `GET/POST /api/businesses/{business_id}/succession-plans`, `GET /api/businesses/{business_id}/succession-plans/{plan_id}` | Persist autosaved wizard drafts, validate payload and asset eligibility, manage multi-plan listing and retrieval with allowed state transitions. |
| **Successors & Allocations** | `business_succession/domain.rs`, `business_succession/services.rs` | Coordinated via plan submission and `SuccessorService` | Store normalized successor records, enforce unique emails and exact `10,000` basis-points (100%) allocation totals, track KYC readiness. |
| **Guardians & Approvals** | `business_succession/mod.rs`, `business_succession/services.rs` | `GET/POST /api/businesses/{business_id}/succession-plans/{plan_id}/guardians`, `PUT/DELETE .../guardians/{guardian_id}`, `POST .../approval-requests`, `GET/POST .../approvals` | Owner-only guardian management with an append-only history; notify downstream consumers through the outbox; accept one immutable, deadline-bound decision from each assigned guardian and calculate the request quorum. |
| **Proof of Life** | `business_succession/services.rs`, `inactivity_watchdog.rs` | `PUT .../proof-of-life`, `GET/POST .../check-ins` | Link a Business Succession plan to its active owner plan, reuse its inactivity schedule and deadline, record check-ins/recovery/missed events, and prevent the watchdog from triggering paused or unconfirmed linked plans. |
| **Activation & Lifecycle Transitions** | `business_plan_activation.rs`, `business_succession/services.rs` | `POST /api/business-succession-plans/{plan_id}/activate`, `POST /api/businesses/{business_id}/succession-plans/{plan_id}/transition` | Validate verified businesses, verified assets, assigned guardians and approved quorum; record transaction attempts and activate only after authoritative Soroban confirmation. Direct database lifecycle transitions cannot mark a plan active. |
| **Documents** | `plan_documents.rs`, `kyc_documents.rs` | `/api/plans/{id}/documents/*`, `/api/business-documents/upload` | Immutable versioned document centre with explicit per-wallet access grants. |
| **Execution Tracking & Overview** | `execution_status.rs`, `business_succession/mod.rs`, `business_succession/soroban.rs` | `GET /api/businesses/{business_id}/succession/overview`, `GET /api/plans/{id}/execution-status` | Aggregate business succession readiness, track idempotent Soroban transactions, derive stage-by-stage execution status without leaking raw failure text. |

---

## 3. Ownership & Authorization Rules

All Business Succession routes enforce two strict layers:

1. **Cryptographic Wallet Authentication (`auth.rs`)**:
   - Requests pass through `signature_auth_middleware`, verifying an Ed25519 or SEP-53 signature over `"{unix_seconds}.{body}"` within a 5-minute replay-protected window (`PROCESSED_SIGNATURES`).
   - **Platform Admin JWTs are explicitly rejected** (`business_access::caller_wallet` fails closed for non-wallet contexts). Only a business's own collaborators can inspect or mutate its succession data.
2. **Database-Backed RBAC (`business_succession/authz.rs` & `business_access.rs`)**:
   - Every handler re-reads the caller's active row in `business_collaborators` (`status = 'active'`) from PostgreSQL so revocations and role demotions apply immediately on the next request.
   - Each business has **at most one `owner`** (enforced by partial unique index `business_collaborators_one_owner_idx`).

### Role & Permission Matrix

| Action (`SuccessionAction`) | Required Permission | `owner` | `admin` | `editor` | `viewer` |
| --- | --- | :---: | :---: | :---: | :---: |
| `ViewBusiness`, `ViewExecutionStatus` | `ViewSuccession` | Yes | Yes | Yes | Yes |
| `RegisterAsset`, `RemoveAsset`, `ManageSuccessors`, `EditPlanDraft` | `EditSuccession` | Yes | Yes | Yes | No |
| `UpdateBusinessProfile`, `ManageCollaborators`, `ApprovePlan` | `ManageAccess` | Yes | Yes | No | No |
| `ManageAdmins` | `ManageAdmins` | Yes | No | No | No |
| `SubmitPlan`, `ActivatePlan`, `TriggerExecution`, `CancelPlan` | Owner-only | Yes | No | No | No |

---

## 4. Database Entities & Relationships

The relational model builds on existing migrations (`20261221000001` through `20261223000000`) and the BE-BS-01 foundation migration (`20261224000000_create_business_succession_foundation.up.sql`):

```mermaid
erDiagram
    businesses ||--o{ business_collaborators : has
    businesses ||--o{ business_access_events : logs
    businesses ||--o{ business_assets : owns
    businesses ||--o{ business_succession_drafts : stores
    businesses ||--o{ business_succession_plans : configures
    businesses ||--o{ business_plan_links : links
    businesses ||--o{ business_succession_events : emits

    business_assets ||--o{ business_asset_documents : attaches
    business_assets ||--o{ business_asset_plans : assigned_to

    business_succession_plans ||--o{ business_succession_successors : allocates
    business_succession_plans ||--o{ business_succession_approvals : requires
    business_succession_plans ||--o{ business_succession_transactions : submits
    business_succession_plans }o--o| plans : links_to_core_plan

    plans ||--o{ business_asset_plans : covers
    plans ||--o{ business_plan_links : belongs_to
    plans ||--o{ plan_documents : attaches
    plans ||--o{ beneficiaries : distributes_to
    plans ||--o{ emergency_requests : escalates
```

### Entity Inventory

- **`businesses`** *(BE-BS-02)*: Business identity, `owner_account`, `name`, `description`, `industry`, `registration_number`, `jurisdiction`, `country`, `address`, `website`, `logo_url`, `registration_documents`, verification `status` (`draft | pending | verified | rejected`), `created_at`, `updated_at`, and soft-delete `deleted_at`. Protected by partial unique indexes on `(lower(trim(jurisdiction)), lower(trim(registration_number)))` where `deleted_at IS NULL` and indexed for active owner and verification status queries. Managed via `business_succession::profiles::BusinessProfileRepository`.
- **`business_collaborators`**: Multi-tenant membership mapping `(business_id, wallet_address)` to `role` and `status` (`pending | active | revoked`).
- **`business_access_events`**: Append-only audit trail of collaborator invitations, role changes, and revocations.
- **`business_assets` / `business_asset_documents` / `business_asset_plans`**: On-chain and off-chain asset records, supporting evidence blobs, soft-delete (`removed_at`), and plan assignments.
- **`business_succession_drafts`**: Per-`(owner_wallet, business_id)` autosaved wizard state.
- **`business_succession_plans`**: Multi-plan configuration per business with full lifecycle `status`, `required_approvals`, optional `linked_plan_id` (to `plans.id`), and `on_chain_plan_id`.
- **`business_succession_successors`**: Normalized successor records with `allocation_bps` (`1..=10000`), unique email per plan, optional Stellar wallet, and `kyc_status`.
- **`business_succession_approvals`**: Per-approver decision records (`pending | approved | rejected | expired`) with optional reason and signature digest.
- **`business_succession_transactions`**: Idempotent Soroban transaction ledger (`idempotency_key`, `operation`, `contract_id`, `tx_hash`, `status`, `attempts`, `last_error`).
- **`business_succession_events`**: Transactional outbox for domain events consumed by webhook and WebSocket workers.

---

## 5. Integration Boundaries with Soroban

Database and smart-contract responsibilities are strictly separated so off-chain metadata never bloats ledger storage and on-chain custody never depends on off-chain trust:

| Responsibility | PostgreSQL (Off-Chain) | Soroban Contract (On-Chain) |
| --- | --- | --- |
| Business profile, KYC/legal docs, collaborator RBAC | **Authoritative** | None |
| Off-chain asset metadata, valuations, supporting PDFs | **Authoritative** | None |
| Plan drafts, approval coordination, audit & outbox events | **Authoritative** | None |
| Vault custody, proof-of-life timestamps, yield accounting | Cached projection | **Authoritative** |
| Inactivity trigger verification & beneficiary share settlement | Execution tracking | **Authoritative** |
| Transaction retries, crash recovery, idempotency keys | **Authoritative** | Enforces sequence & replay safety |

### Boundary Mechanics (`business_succession/soroban.rs`)

- **Artifact Verification**: `StellarSubmitClient::verify_contract_artifact` verifies the deployed contract's WASM SHA-256 hash against `EXPECTED_WASM_HASH` at startup before any transaction is submitted.
- **Adapter Isolation**: `StellarSorobanAdapter` wraps `StellarSubmitClient`. Environments without `SOROBAN_RPC_URL` / `INHERITANCE_CONTRACT_ID` / `STELLAR_SIGNER_SECRET` fail cleanly with `SorobanBoundaryError::NotConfigured`.
- **Deterministic Idempotency Keys**: `derive_idempotency_key(business_id, plan_id, operation, nonce)` hashes inputs with SHA-256 (`bs-tx-<hex>`) and enforces uniqueness in `business_succession_transactions` so retries never duplicate on-chain invocations.
- **Crash Recovery**: Mirroring `inactivity_watchdog.rs`, plans enter `triggering` before RPC submission and transactions move through `prepared -> simulated -> submitted -> confirmed | timed_out | failed`. Stale in-flight rows can be safely reconciled against Soroban RPC `getTransaction` before re-submitting.

---

## 6. Event & Transaction Processing Patterns

1. **Transactional Outbox (`business_succession/events.rs`)**:
   - Every state-changing service method writes its `DomainEvent` to `business_succession_events` inside the **same `sqlx::Transaction`** as the state mutation (`record_event_in_tx`).
   - Either both the state change and the event commit, or neither does — eliminating dual-write drift.
2. **Competing-Consumer Polling**:
   - Outbox and webhook dispatchers claim pending rows using `SELECT ... WHERE status = 'pending' AND (next_attempt_at IS NULL OR next_attempt_at <= NOW()) ORDER BY id ASC LIMIT N FOR UPDATE SKIP LOCKED` (matching `webhooks.rs`).
   - Singleton scheduled sweeps (such as `InactivityWatchdogService`) acquire PostgreSQL advisory locks (`pg_try_advisory_lock`) so multi-replica deployments never race.
3. **Bounded Exponential Backoff (`RetryPolicy`)**:
   - Transient delivery or RPC errors retry with `initial_backoff * 2^(attempt - 1)` capped at `max_backoff` up to `max_attempts`, after which rows move to `failed` for operator inspection.
4. **Real-Time & External Fan-Out**:
   - Published events fan out to HMAC-SHA256 signed webhooks (`webhooks.rs`) and live WebSocket channels (`ws.rs`).

---

## 7. State Transitions

### 7.1 Business Profile (`BusinessProfileStatus`)

```mermaid
stateDiagram-v2
    [*] --> draft
    draft --> pending
    pending --> verified
    pending --> rejected
    pending --> draft
    verified --> pending : legal details changed
    rejected --> draft
    rejected --> pending
```

### 7.2 Asset Verification (`AssetVerificationStatus`)

```mermaid
stateDiagram-v2
    [*] --> unverified
    unverified --> pending
    pending --> verified
    pending --> rejected
    verified --> pending : re-verification
    rejected --> pending
```

### 7.3 Succession Plan (`SuccessionPlanStatus`)

```mermaid
stateDiagram-v2
    [*] --> draft
    draft --> submitted
    draft --> cancelled
    submitted --> pending_approval
    submitted --> active : single-owner quorum
    submitted --> draft
    submitted --> cancelled
    pending_approval --> active : approval quorum met
    pending_approval --> draft
    pending_approval --> cancelled
    active --> paused
    paused --> active
    active --> triggering
    active --> cancelled
    paused --> cancelled
    triggering --> triggered
    triggering --> failed
    triggered --> executing
    triggered --> failed
    executing --> completed
    executing --> failed
    failed --> triggering : retry trigger
    failed --> executing : retry payout
    failed --> cancelled
    completed --> [*]
    cancelled --> [*]
```

### 7.4 Soroban Transaction (`TxLifecycleStatus`)

```mermaid
stateDiagram-v2
    [*] --> prepared
    prepared --> simulated
    prepared --> failed
    simulated --> submitted
    simulated --> failed
    submitted --> confirmed
    submitted --> timed_out
    submitted --> failed
    timed_out --> submitted : retry
    timed_out --> confirmed : reconciled on-chain
    timed_out --> failed
    failed --> prepared : fresh retry
    confirmed --> [*]
```

---

## 8. Alignment with Existing InheritX Conventions

- **Feature Flags**: All Business Succession code compiles cleanly under both default features and `--no-default-features` (no Redis, Prometheus, or PDF dependency required).
- **Error Envelope**: All handlers return `{ "error": "..." }` on failure and `{ "status": "ok", "data": ... }` on success, never exposing raw database or RPC error strings to callers.
- **Basis Points Math**: Successor shares use integer basis points (`TOTAL_ALLOCATION_BPS = 10_000`), matching the Soroban inheritance contract and `business_assets.ownership_share_bps`.
- **Graceful Shutdown**: Any future outbox/execution background workers subscribe to `tokio::sync::watch::Receiver<bool>` in `main.rs` and exit within the 15-second grace window.
