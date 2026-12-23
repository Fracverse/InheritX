//! Database-backed coverage for reviewing and activating Business Succession
//! plans, with a local stand-in for Soroban RPC.
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other DB suites in this crate.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::{
    create_router,
    stellar_submit::{SorobanConfig, StellarSubmitClient, TESTNET_PASSPHRASE},
    AppState, DbManager, PlanCache,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use stellar_xdr::{
    AccountId, ContractId, DecoratedSignature, Hash, HostFunction, InvokeContractArgs,
    InvokeHostFunctionOp, Limits, Memo, MuxedAccount, Operation, OperationBody, Preconditions,
    PublicKey, ScAddress, ScBytes, ScSymbol, ScVal, SequenceNumber, Signature, SignatureHint,
    Transaction, TransactionEnvelope, TransactionExt, TransactionV1Envelope, Uint256, VecM,
    WriteXdr,
};
use tower::ServiceExt;
use uuid::Uuid;

const CONTRACT: [u8; 32] = [9; 32];
const CLOSED_AT: i64 = 1_800_000_000;

async fn pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("WATCHDOG_TEST_DATABASE_URL").ok()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply to the test database");
    Some(pool)
}

struct Wallet(SigningKey);

impl Wallet {
    fn new() -> Self {
        Self(SigningKey::generate(&mut rand::thread_rng()))
    }

    fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    fn address(&self) -> String {
        stellar_strkey::ed25519::PublicKey(self.public_key()).to_string()
    }
}

/// Signatures are single-use, so every request needs its own timestamp.
fn next_timestamp() -> i64 {
    static OFFSET: AtomicI64 = AtomicI64::new(0);
    chrono::Utc::now().timestamp() - 200 + OFFSET.fetch_add(1, Ordering::Relaxed)
}

/// What the stand-in RPC answers to `getTransaction`: a JSON-RPC response body
/// without its envelope fields, plus the hashes it was asked for.
#[derive(Default)]
struct Rpc {
    answer: Mutex<Value>,
    asked: Mutex<Vec<String>>,
}

impl Rpc {
    fn succeed_with(&self, envelope: &TransactionEnvelope) {
        *self.answer.lock().unwrap() = json!({ "result": {
            "status": "SUCCESS",
            "envelopeXdr": envelope.to_xdr_base64(Limits::none()).unwrap(),
            "createdAt": CLOSED_AT.to_string(),
        }});
    }

    fn answer(&self, value: Value) {
        *self.answer.lock().unwrap() = value;
    }
}

async fn spawn_rpc() -> (Arc<Rpc>, String) {
    let rpc = Arc::new(Rpc::default());
    let shared = rpc.clone();
    let app = axum::Router::new().route(
        "/",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let rpc = shared.clone();
            async move {
                assert_eq!(body["method"], "getTransaction");
                let hash = body["params"]["hash"].as_str().unwrap().to_string();
                rpc.asked.lock().unwrap().push(hash);
                axum::Json(rpc.answer.lock().unwrap().clone())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (rpc, url)
}

fn app(pool: sqlx::PgPool, rpc_url: Option<String>) -> axum::Router {
    let mut stellar_submit =
        StellarSubmitClient::new("https://horizon-testnet.stellar.org".to_string());
    if let Some(rpc_url) = rpc_url {
        stellar_submit = stellar_submit
            .with_soroban(SorobanConfig {
                rpc_url,
                contract_id: stellar_strkey::Contract(CONTRACT).to_string(),
                network_passphrase: TESTNET_PASSPHRASE.to_string(),
                signer_secret: stellar_strkey::ed25519::PrivateKey([5; 32]).to_string(),
                poll_interval: Duration::from_millis(50),
                poll_timeout: Duration::from_secs(1),
            })
            .unwrap();
    }
    create_router(Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: pool,
        kyc_webhook_secret: None,
        kyc_max_resubmit_attempts: 3,
        apy_config: inheritx_backend::yield_calculator::ApyConfig::default(),
        plan_cache: PlanCache::disabled(),
        plan_statistics_cache_ttl_secs: 60,
        apy_cache: dashmap::DashMap::new(),
        kyc_tx: tokio::sync::broadcast::channel(16).0,
        status_tx: tokio::sync::broadcast::channel(16).0,
        announcement_tx: tokio::sync::broadcast::channel(16).0,
        stellar_submit,
        read_pool: None,
        lending: None,
    }))
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    Wallet(key): &Wallet,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    let timestamp = next_timestamp();
    let digest = Sha256::digest(format!("Stellar Signed Message:\n{timestamp}.{body}").as_bytes());
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("User-Agent", "InheritX-Test/1.0")
        .header("Content-Type", "application/json")
        .header("X-Public-Key", hex::encode(key.verifying_key().to_bytes()))
        .header("X-Timestamp", timestamp.to_string())
        .header("X-Signature", hex::encode(key.sign(&digest).to_bytes()))
        .body(Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

struct Business {
    id: Uuid,
    asset: Uuid,
    owner: Wallet,
    viewer: Wallet,
}

async fn insert_business(pool: &sqlx::PgPool) -> Business {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO businesses (name, country) VALUES ('Harbour Holdings', 'NG') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let (owner, viewer) = (Wallet::new(), Wallet::new());
    for (wallet, role) in [(&owner, "owner"), (&viewer, "viewer")] {
        sqlx::query(
            "INSERT INTO business_collaborators (business_id, name, wallet_address, role, status) \
             VALUES ($1, 'Member', $2, $3, 'active')",
        )
        .bind(id)
        .bind(wallet.address())
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    }
    let asset = sqlx::query_scalar(
        "INSERT INTO business_assets (business_id, registered_by, name, category, ledger_type) \
         VALUES ($1, 'GREGISTRANT', 'Harbour Warehouse', 'property', 'off_chain') RETURNING id",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    Business {
        id,
        asset,
        owner,
        viewer,
    }
}

fn configuration(business: &Business) -> Value {
    json!({
        "businessId": business.id,
        "assets": [business.asset],
        "successors": [{"name": "Ada", "email": "ada@example.test", "wallet": "",
                        "relationship": "Partner", "allocation": 100}],
        "condition": "owner_death",
        "guardianCount": 2,
    })
}

/// Submits a plan and returns its details URL and the details themselves.
async fn submit_plan(app: &axum::Router, business: &Business) -> (String, Value) {
    let (status, plan) = send(
        app,
        "POST",
        &format!("/api/businesses/{}/succession-plans", business.id),
        &business.owner,
        Some(configuration(business)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let uri = format!(
        "/api/business-succession-plans/{}",
        plan["id"].as_str().unwrap()
    );
    let (status, details) = send(app, "GET", &uri, &business.owner, None).await;
    assert_eq!(status, StatusCode::OK, "{details}");
    (uri, details)
}

fn bytes(hex_value: &Value) -> ScVal {
    let bytes = hex::decode(hex_value.as_str().unwrap()).unwrap();
    ScVal::Bytes(ScBytes(bytes.try_into().unwrap()))
}

/// The invocation the owner's wallet signs for the plan in `details`.
fn activation_call(owner: &Wallet, details: &Value) -> InvokeContractArgs {
    let owner = ScVal::Address(ScAddress::Account(AccountId(
        PublicKey::PublicKeyTypeEd25519(Uint256(owner.public_key())),
    )));
    InvokeContractArgs {
        contract_address: ScAddress::Contract(ContractId(Hash(CONTRACT))),
        function_name: ScSymbol("activate_business_plan".try_into().unwrap()),
        args: vec![
            owner,
            bytes(&details["activation"]["plan_reference"]),
            bytes(&details["activation"]["configuration_hash"]),
        ]
        .try_into()
        .unwrap(),
    }
}

fn envelope(calls: Vec<InvokeContractArgs>) -> TransactionEnvelope {
    let operations: Vec<_> = calls
        .into_iter()
        .map(|call| Operation {
            source_account: None,
            body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
                host_function: HostFunction::InvokeContract(call),
                auth: VecM::default(),
            }),
        })
        .collect();
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx: Transaction {
            source_account: MuxedAccount::Ed25519(Uint256([1; 32])),
            fee: 100,
            seq_num: SequenceNumber(1),
            cond: Preconditions::None,
            memo: Memo::None,
            operations: operations.try_into().unwrap(),
            ext: TransactionExt::V0,
        },
        signatures: vec![DecoratedSignature {
            hint: SignatureHint([0; 4]),
            signature: Signature(vec![0; 64].try_into().unwrap()),
        }]
        .try_into()
        .unwrap(),
    })
}

/// A transaction hash no other test uses: hashes are unique across plans.
fn new_hash() -> String {
    hex::encode(Sha256::digest(Uuid::new_v4().as_bytes()))
}

async fn activate(
    app: &axum::Router,
    uri: &str,
    wallet: &Wallet,
    hash: &str,
) -> (StatusCode, Value) {
    send(
        app,
        "POST",
        &format!("{uri}/activate"),
        wallet,
        Some(json!({ "transaction_hash": hash })),
    )
    .await
}

#[tokio::test]
async fn the_review_resolves_details_and_lists_what_is_missing() {
    let Some(pool) = pool().await else { return };
    let app = app(pool.clone(), None);
    let business = insert_business(&pool).await;
    let draft_uri = format!("/api/businesses/{}/succession-draft", business.id);
    let review_uri = format!("/api/businesses/{}/succession-review", business.id);

    let (status, _) = send(&app, "GET", &review_uri, &business.owner, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let mut draft = configuration(&business);
    draft["successors"][0]["allocation"] = json!(90);
    send(
        &app,
        "PUT",
        &draft_uri,
        &business.owner,
        Some(draft.clone()),
    )
    .await;
    let (status, review) = send(&app, "GET", &review_uri, &business.owner, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review["configuration"], draft);
    assert_eq!(review["business"]["name"], "Harbour Holdings");
    assert_eq!(review["assets"][0]["name"], "Harbour Warehouse");
    assert_eq!(
        review["unresolved_requirements"][0]["section"],
        "allocations"
    );

    send(
        &app,
        "PUT",
        &draft_uri,
        &business.owner,
        Some(configuration(&business)),
    )
    .await;
    let (_, review) = send(&app, "GET", &review_uri, &business.owner, None).await;
    assert_eq!(review["unresolved_requirements"], json!([]));

    for wallet in [&business.viewer, &Wallet::new()] {
        let (status, _) = send(&app, "GET", &review_uri, wallet, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn details_show_only_what_the_caller_may_see_and_do() {
    let Some(pool) = pool().await else { return };
    let (_, rpc_url) = spawn_rpc().await;
    let app = app(pool.clone(), Some(rpc_url));
    let business = insert_business(&pool).await;
    let (uri, details) = submit_plan(&app, &business).await;

    assert_eq!(details["status"], "submitted");
    assert_eq!(details["business"]["name"], "Harbour Holdings");
    assert_eq!(details["assets"][0]["name"], "Harbour Warehouse");
    assert_eq!(details["configuration"], configuration(&business));
    assert_eq!(details["activated_at"], Value::Null);
    assert_eq!(details["activation_tx_hash"], Value::Null);
    assert_eq!(
        details["permitted_actions"],
        json!(["activate", "withdraw"])
    );
    assert_eq!(
        details["activation"]["contract_id"],
        stellar_strkey::Contract(CONTRACT).to_string()
    );

    let (status, viewed) = send(&app, "GET", &uri, &business.viewer, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(viewed["permitted_actions"], json!([]));

    let (status, _) = send(&app, "GET", &uri, &Wallet::new(), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Access ends with the collaboration, even for the wallet that submitted.
    sqlx::query("UPDATE business_collaborators SET status = 'revoked' WHERE business_id = $1")
        .bind(business.id)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = send(&app, "GET", &uri, &business.owner, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_verified_transaction_activates_the_plan_once() {
    let Some(pool) = pool().await else { return };
    let (rpc, rpc_url) = spawn_rpc().await;
    let app = app(pool.clone(), Some(rpc_url));
    let business = insert_business(&pool).await;
    let (uri, details) = submit_plan(&app, &business).await;
    let hash = new_hash();
    rpc.succeed_with(&envelope(vec![activation_call(&business.owner, &details)]));

    let (status, active) = activate(&app, &uri, &business.owner, &hash.to_uppercase()).await;
    assert_eq!(status, StatusCode::OK, "{active}");
    assert_eq!(rpc.asked.lock().unwrap().as_slice(), [hash.clone()]);
    assert_eq!(active["status"], "active");
    assert_eq!(active["activation_tx_hash"], hash);
    assert_eq!(active["permitted_actions"], json!([]));
    let activated_at: chrono::DateTime<chrono::Utc> =
        active["activated_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(activated_at.timestamp(), CLOSED_AT);

    let (_, reloaded) = send(&app, "GET", &uri, &business.owner, None).await;
    assert_eq!(reloaded, active);

    // Repeating the confirmation is harmless; another transaction is refused.
    let (status, repeated) = activate(&app, &uri, &business.owner, &hash).await;
    assert_eq!((status, repeated), (StatusCode::OK, active));
    let (status, _) = activate(&app, &uri, &business.owner, &new_hash()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(
        &app,
        "POST",
        &format!("{uri}/withdraw"),
        &business.owner,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // The asset is now committed, so a second plan for it cannot be activated.
    let (_, second) = submit_plan(&app, &business).await;
    assert_eq!(second["unresolved_requirements"][0]["section"], "assets");
    assert_eq!(second["permitted_actions"], json!(["withdraw"]));
}

#[tokio::test]
async fn unproven_transactions_never_activate_a_plan() {
    let Some(pool) = pool().await else { return };
    let (rpc, rpc_url) = spawn_rpc().await;
    let app = app(pool.clone(), Some(rpc_url));
    let business = insert_business(&pool).await;
    let (uri, details) = submit_plan(&app, &business).await;
    let (_, other_plan) = submit_plan(&app, &business).await;
    let call = || activation_call(&business.owner, &details);
    let success = |calls: Vec<InvokeContractArgs>| {
        json!({ "result": {
            "status": "SUCCESS",
            "envelopeXdr": envelope(calls).to_xdr_base64(Limits::none()).unwrap(),
        }})
    };
    let swap_arg = |index: usize, value: ScVal| {
        let mut call = call();
        let mut args = call.args.to_vec();
        args[index] = value;
        call.args = args.try_into().unwrap();
        call
    };

    let mut other_contract = call();
    other_contract.contract_address = ScAddress::Contract(ContractId(Hash([8; 32])));
    let mut other_function = call();
    other_function.function_name = ScSymbol("store_will_hash".try_into().unwrap());

    let failed = json!({ "result": { "status": "FAILED", "resultXdr": "AAAA" } });
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    for (case, answer, expected) in [
        ("failed on-chain", failed, unprocessable),
        (
            "unknown to the network",
            json!({ "result": { "status": "NOT_FOUND" } }),
            StatusCode::CONFLICT,
        ),
        (
            "RPC error",
            json!({ "error": { "code": -1, "message": "down" } }),
            StatusCode::BAD_GATEWAY,
        ),
        (
            "success without an envelope",
            json!({ "result": { "status": "SUCCESS" } }),
            StatusCode::BAD_GATEWAY,
        ),
        (
            "another contract",
            success(vec![other_contract]),
            unprocessable,
        ),
        (
            "another function",
            success(vec![other_function]),
            unprocessable,
        ),
        (
            "another owner",
            success(vec![activation_call(&business.viewer, &details)]),
            unprocessable,
        ),
        (
            "another plan",
            success(vec![swap_arg(
                1,
                bytes(&other_plan["activation"]["plan_reference"]),
            )]),
            unprocessable,
        ),
        (
            "another configuration",
            success(vec![swap_arg(
                2,
                bytes(&other_plan["activation"]["configuration_hash"]),
            )]),
            unprocessable,
        ),
        (
            "two operations",
            success(vec![call(), call()]),
            unprocessable,
        ),
    ] {
        rpc.answer(answer);
        let (status, body) = activate(&app, &uri, &business.owner, &new_hash()).await;
        assert_eq!(status, expected, "{case}: {body}");
        assert!(body["error"].is_string(), "{case}");
        let (_, plan) = send(&app, "GET", &uri, &business.owner, None).await;
        assert_eq!(plan["status"], "submitted", "{case}");
        assert_eq!(plan["activation_tx_hash"], Value::Null, "{case}");
    }

    // The database refuses an active plan without its proof as well.
    let forced = sqlx::query(
        "UPDATE business_succession_plans SET status = 'active' WHERE business_id = $1",
    )
    .bind(business.id)
    .execute(&pool)
    .await;
    assert!(forced.is_err());
}

#[tokio::test]
async fn activation_needs_the_owner_and_every_requirement() {
    let Some(pool) = pool().await else { return };
    let (rpc, rpc_url) = spawn_rpc().await;
    let app = app(pool.clone(), Some(rpc_url));
    let business = insert_business(&pool).await;
    let (uri, details) = submit_plan(&app, &business).await;
    rpc.succeed_with(&envelope(vec![activation_call(&business.owner, &details)]));

    let (status, _) = activate(&app, &uri, &business.viewer, &new_hash()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = activate(&app, &uri, &Wallet::new(), &new_hash()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = activate(&app, &uri, &business.owner, "not-a-hash").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    sqlx::query("UPDATE business_assets SET removed_at = now() WHERE id = $1")
        .bind(business.asset)
        .execute(&pool)
        .await
        .unwrap();
    let (_, plan) = send(&app, "GET", &uri, &business.owner, None).await;
    assert_eq!(plan["assets"][0]["available"], false);
    assert_eq!(plan["permitted_actions"], json!(["withdraw"]));
    let (status, body) = activate(&app, &uri, &business.owner, &new_hash()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["unresolved_requirements"][0]["section"], "assets");
    assert!(rpc.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_a_configured_contract_nothing_can_be_activated() {
    let Some(pool) = pool().await else { return };
    let app = app(pool.clone(), None);
    let business = insert_business(&pool).await;
    let (uri, details) = submit_plan(&app, &business).await;
    assert_eq!(details["activation"]["contract_id"], Value::Null);
    let (status, body) = activate(&app, &uri, &business.owner, &new_hash()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["error"].as_str().unwrap().contains("not configured"));
}

#[tokio::test]
async fn withdrawing_cancels_the_plan_and_restores_an_editable_draft() {
    let Some(pool) = pool().await else { return };
    let app = app(pool.clone(), None);
    let business = insert_business(&pool).await;
    let (uri, _) = submit_plan(&app, &business).await;
    let withdraw = format!("{uri}/withdraw");

    let (status, _) = send(&app, "POST", &withdraw, &business.viewer, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(&app, "POST", &withdraw, &business.owner, None).await;
    assert_eq!(status, StatusCode::OK);

    let (_, plan) = send(&app, "GET", &uri, &business.owner, None).await;
    assert_eq!(plan["status"], "cancelled");
    assert_eq!(plan["permitted_actions"], json!([]));
    let (status, draft) = send(
        &app,
        "GET",
        &format!("/api/businesses/{}/succession-draft", business.id),
        &business.owner,
        None,
    )
    .await;
    assert_eq!((status, draft), (StatusCode::OK, configuration(&business)));
}
