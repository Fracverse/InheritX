//! Lending pool endpoints against a database and a mock Soroban RPC/Horizon
//! (issue #1270).
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other DB suites in this crate.

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    routing::{get, post},
    Json, Router,
};
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::lending::{address_scval, LendingClient};
use inheritx_backend::stellar_submit::{SorobanConfig, StellarSubmitClient, TESTNET_PASSPHRASE};
use inheritx_backend::{create_router, AppState, DbManager, PlanCache};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stellar_xdr::{
    ContractId, DecoratedSignature, ExtensionPoint, Hash, HostFunction, InvokeContractArgs,
    InvokeHostFunctionOp, Limits, Memo, MuxedAccount, Operation, OperationBody, Preconditions,
    ReadXdr, ScAddress, ScMap, ScMapEntry, ScSymbol, ScVal, SequenceNumber, Signature,
    SignatureHint, SorobanTransactionData, SorobanTransactionMeta, SorobanTransactionMetaExt,
    Transaction, TransactionEnvelope, TransactionExt, TransactionMeta, TransactionMetaV3,
    TransactionV1Envelope, Uint256, VecM, WriteXdr,
};
use tower::ServiceExt;

const CONTRACT: [u8; 32] = [2; 32];
const ASSET: [u8; 32] = [5; 32];

static TIMESTAMP_OFFSET: AtomicI64 = AtomicI64::new(0);
static SEQUENCE: AtomicI64 = AtomicI64::new(1);

/// The lending contract as the mock network presents it.
struct Chain {
    total_deposits: u64,
    total_shares: u64,
    total_borrowed: u64,
    is_paused: bool,
    borrow_rate_bps: u32,
    shares_of: u64,
    /// Result of simulating `deposit`/`withdraw`.
    invocation: Result<u64, &'static str>,
    /// Result the ledger reports once the transaction is included.
    settled: u64,
    send_status: &'static str,
    transaction_status: &'static str,
    sent: usize,
}

impl Default for Chain {
    fn default() -> Self {
        Self {
            total_deposits: 10_000,
            total_shares: 5_000,
            total_borrowed: 5_000,
            is_paused: false,
            borrow_rate_bps: 4_000,
            shares_of: 500,
            invocation: Ok(50),
            settled: 49,
            send_status: "PENDING",
            transaction_status: "SUCCESS",
            sent: 0,
        }
    }
}

type SharedChain = Arc<Mutex<Chain>>;

fn symbol(value: &str) -> ScVal {
    ScVal::Symbol(ScSymbol(value.try_into().unwrap()))
}

fn pool_state(chain: &Chain) -> ScVal {
    let entries = [
        ("base_rate_bps", ScVal::U32(100)),
        ("is_paused", ScVal::Bool(chain.is_paused)),
        ("multiplier_bps", ScVal::U32(2_000)),
        ("reserve_factor_bps", ScVal::U32(1_000)),
        ("total_borrowed", ScVal::U64(chain.total_borrowed)),
        ("total_deposits", ScVal::U64(chain.total_deposits)),
        ("total_shares", ScVal::U64(chain.total_shares)),
    ]
    .into_iter()
    .map(|(key, val)| ScMapEntry {
        key: symbol(key),
        val,
    })
    .collect::<Vec<_>>();
    ScVal::Map(Some(ScMap(entries.try_into().unwrap())))
}

fn called_function(envelope: &str) -> String {
    let TransactionEnvelope::Tx(envelope) =
        TransactionEnvelope::from_xdr_base64(envelope, Limits::none()).unwrap()
    else {
        panic!("unexpected envelope");
    };
    let OperationBody::InvokeHostFunction(op) = &envelope.tx.operations[0].body else {
        panic!("unexpected operation");
    };
    let HostFunction::InvokeContract(call) = &op.host_function else {
        panic!("unexpected host function");
    };
    call.function_name.0.to_string()
}

async fn rpc(State(chain): State<SharedChain>, Json(body): Json<Value>) -> Json<Value> {
    let mut chain = chain.lock().unwrap();
    let result = match body["method"].as_str().unwrap() {
        "simulateTransaction" => {
            let value =
                match called_function(body["params"]["transaction"].as_str().unwrap()).as_str() {
                    "get_pool_state" => Ok(pool_state(&chain)),
                    "get_current_interest_rate" => Ok(ScVal::U32(chain.borrow_rate_bps)),
                    "get_shares_of" => Ok(ScVal::U64(chain.shares_of)),
                    "deposit" | "withdraw" => chain.invocation.map(ScVal::U64),
                    other => panic!("unexpected call to {other}"),
                };
            match value {
                Ok(value) => json!({
                    "transactionData": SorobanTransactionData::default()
                        .to_xdr_base64(Limits::none()).unwrap(),
                    "minResourceFee": "100",
                    "results": [{ "auth": [], "xdr": value.to_xdr_base64(Limits::none()).unwrap() }],
                }),
                Err(error) => json!({ "error": error }),
            }
        }
        "sendTransaction" => {
            chain.sent += 1;
            json!({ "status": chain.send_status })
        }
        "getTransaction" => {
            let meta = TransactionMeta::V3(TransactionMetaV3 {
                ext: ExtensionPoint::V0,
                tx_changes_before: Default::default(),
                operations: VecM::default(),
                tx_changes_after: Default::default(),
                soroban_meta: Some(SorobanTransactionMeta {
                    ext: SorobanTransactionMetaExt::V0,
                    events: VecM::default(),
                    return_value: ScVal::U64(chain.settled),
                    diagnostic_events: VecM::default(),
                }),
            });
            json!({
                "status": chain.transaction_status,
                "oldestLedgerCloseTime": "0",
                "resultMetaXdr": meta.to_xdr_base64(Limits::none()).unwrap(),
            })
        }
        other => panic!("unexpected RPC method {other}"),
    };
    Json(json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
}

struct Harness {
    app: Router,
    chain: SharedChain,
    pool: sqlx::PgPool,
    key: SigningKey,
}

async fn harness(chain: Chain) -> Option<Harness> {
    let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
        eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply to the test database");

    let chain = Arc::new(Mutex::new(chain));
    let network = Router::new()
        .route("/", post(rpc))
        .route(
            "/accounts/{id}",
            get(|| async { Json(json!({ "sequence": "1" })) }),
        )
        .with_state(chain.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, network).await.unwrap() });

    let submit = StellarSubmitClient::new(url.clone())
        .with_soroban(SorobanConfig {
            rpc_url: url,
            contract_id: stellar_strkey::Contract(CONTRACT).to_string(),
            network_passphrase: TESTNET_PASSPHRASE.to_string(),
            signer_secret: stellar_strkey::ed25519::PrivateKey([3; 32]).to_string(),
            poll_interval: Duration::from_millis(10),
            poll_timeout: Duration::from_millis(50),
        })
        .unwrap();
    let lending =
        LendingClient::new(submit.clone(), &stellar_strkey::Contract(ASSET).to_string()).unwrap();

    let app = create_router(Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: pool.clone(),
        read_pool: None,
        lending: Some(Arc::new(lending)),
        kyc_webhook_secret: None,
        kyc_max_resubmit_attempts: 3,
        apy_config: inheritx_backend::yield_calculator::ApyConfig::default(),
        plan_cache: PlanCache::disabled(),
        plan_statistics_cache_ttl_secs: 60,
        apy_cache: dashmap::DashMap::new(),
        kyc_tx: tokio::sync::broadcast::channel(16).0,
        status_tx: tokio::sync::broadcast::channel(16).0,
        announcement_tx: tokio::sync::broadcast::channel(16).0,
        stellar_submit: submit,
    }));
    Some(Harness {
        app,
        chain,
        pool,
        key: SigningKey::generate(&mut rand::thread_rng()),
    })
}

fn wallet(key: &SigningKey) -> String {
    stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string()
}

/// A wallet-signed pool call; each one is a distinct transaction.
fn signed_call(function: &str, depositor: &SigningKey, asset: [u8; 32], value: u64) -> String {
    let args: VecM<ScVal> = vec![
        address_scval(&wallet(depositor)).unwrap(),
        ScVal::Address(ScAddress::Contract(ContractId(Hash(asset)))),
        ScVal::U64(value),
    ]
    .try_into()
    .unwrap();
    let operation = Operation {
        source_account: None,
        body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function: HostFunction::InvokeContract(InvokeContractArgs {
                contract_address: ScAddress::Contract(ContractId(Hash(CONTRACT))),
                function_name: ScSymbol(function.try_into().unwrap()),
                args,
            }),
            auth: VecM::default(),
        }),
    };
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx: Transaction {
            source_account: MuxedAccount::Ed25519(Uint256(depositor.verifying_key().to_bytes())),
            fee: 100,
            seq_num: SequenceNumber(SEQUENCE.fetch_add(1, Ordering::Relaxed)),
            cond: Preconditions::None,
            memo: Memo::None,
            operations: vec![operation].try_into().unwrap(),
            ext: TransactionExt::V0,
        },
        signatures: vec![DecoratedSignature {
            hint: SignatureHint([0; 4]),
            signature: Signature(vec![0; 64].try_into().unwrap()),
        }]
        .try_into()
        .unwrap(),
    })
    .to_xdr_base64(Limits::none())
    .unwrap()
}

impl Harness {
    async fn read(&self, uri: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .uri(uri)
            .header("User-Agent", "InheritX-Test/1.0")
            .body(Body::empty())
            .unwrap();
        self.dispatch(request).await
    }

    async fn write(&self, action: &str, body: Value) -> (StatusCode, Value) {
        let body = body.to_string();
        let timestamp =
            chrono::Utc::now().timestamp() - TIMESTAMP_OFFSET.fetch_add(1, Ordering::Relaxed);
        let signature = self.key.sign(format!("{timestamp}.{body}").as_bytes());
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/lending/{action}"))
            .header("User-Agent", "InheritX-Test/1.0")
            .header("Content-Type", "application/json")
            .header(
                "X-Public-Key",
                hex::encode(self.key.verifying_key().to_bytes()),
            )
            .header("X-Signature", hex::encode(signature.to_bytes()))
            .header("X-Timestamp", timestamp.to_string())
            .body(Body::from(body))
            .unwrap();
        self.dispatch(request).await
    }

    async fn dispatch(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn deposit(&self, amount: u64) -> (StatusCode, Value) {
        let xdr = signed_call("deposit", &self.key, ASSET, amount);
        self.write(
            "deposit",
            json!({ "amount": amount.to_string(), "signed_transaction": xdr }),
        )
        .await
    }

    async fn withdraw(&self, shares: u64) -> (StatusCode, Value) {
        let xdr = signed_call("withdraw", &self.key, ASSET, shares);
        self.write(
            "withdraw",
            json!({ "shares": shares.to_string(), "signed_transaction": xdr }),
        )
        .await
    }

    async fn position(&self) -> Value {
        let (status, body) = self
            .read(&format!("/api/lending/shares/{}", wallet(&self.key)))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    fn sent(&self) -> usize {
        self.chain.lock().unwrap().sent
    }
}

#[tokio::test]
async fn pool_state_uses_the_rate_the_contract_charges() {
    let Some(h) = harness(Chain::default()).await else {
        return;
    };
    let (status, body) = h.read("/api/lending/pool-state").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "total_deposits": "10000",
            "total_borrowed": "5000",
            "utilization_rate": 50.0,
            // 40% borrow rate * 50% utilization * 90% kept by suppliers.
            "current_apy": 18.0,
            "reserve_factor": 10.0,
        })
    );
}

#[tokio::test]
async fn a_deposit_is_relayed_and_recorded_with_the_ledger_result() {
    let Some(h) = harness(Chain::default()).await else {
        return;
    };
    let (status, body) = h.deposit(100).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "COMPLETED");
    assert_eq!(body["amount"], "100");
    // What the ledger minted, not what simulation or the backend predicted.
    assert_eq!(body["shares"], "49");

    let position = h.position().await;
    assert_eq!(position["shares"], "500");
    assert_eq!(position["underlying_balance"], "1000");
    // 49 recorded shares are worth 98; the other 451 have no known cost.
    assert_eq!(position["total_earnings"], "-2");
    let history = position["deposit_history"].as_array().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["type"], "DEPOSIT");
    assert_eq!(history[0]["amount"], "100");
    assert_eq!(history[0]["status"], "COMPLETED");
    assert_eq!(history[0]["tx_hash"], body["tx_hash"]);
}

#[tokio::test]
async fn repeating_a_signed_transaction_does_not_send_it_twice() {
    let Some(h) = harness(Chain::default()).await else {
        return;
    };
    let body = json!({
        "amount": "100",
        "signed_transaction": signed_call("deposit", &h.key, ASSET, 100),
    });
    let first = h.write("deposit", body.clone()).await;
    let second = h.write("deposit", body).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(first, second);
    assert_eq!(h.sent(), 1);
}

#[tokio::test]
async fn an_unconfirmed_transaction_is_pending_until_the_ledger_settles_it() {
    let Some(h) = harness(Chain {
        transaction_status: "NOT_FOUND",
        ..Chain::default()
    })
    .await
    else {
        return;
    };
    let (status, body) = h.deposit(100).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "PENDING");

    let position = h.position().await;
    assert_eq!(position["deposit_history"][0]["status"], "PENDING");
    assert_eq!(position["total_earnings"], "0");

    h.chain.lock().unwrap().transaction_status = "SUCCESS";
    assert_eq!(
        h.position().await["deposit_history"][0]["status"],
        "COMPLETED"
    );
}

#[tokio::test]
async fn a_transaction_that_fails_on_chain_is_reported_and_recorded_as_failed() {
    let Some(h) = harness(Chain {
        transaction_status: "FAILED",
        ..Chain::default()
    })
    .await
    else {
        return;
    };
    let (status, body) = h.deposit(100).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["status"], "FAILED");
    assert_eq!(h.position().await["deposit_history"][0]["status"], "FAILED");
}

#[tokio::test]
async fn withdrawals_report_the_released_amount() {
    let Some(h) = harness(Chain {
        invocation: Ok(200),
        settled: 200,
        ..Chain::default()
    })
    .await
    else {
        return;
    };
    let (status, body) = h.withdraw(100).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["shares"], "100");
    assert_eq!(body["amount"], "200");
}

#[tokio::test]
async fn withdrawals_beyond_the_position_or_liquidity_are_refused() {
    let Some(h) = harness(Chain {
        total_borrowed: 9_900,
        ..Chain::default()
    })
    .await
    else {
        return;
    };
    let (status, body) = h.withdraw(501).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "insufficient shares for withdrawal");

    // 100 shares are worth 200, but only 100 of the pool is not lent out.
    let (status, body) = h.withdraw(100).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("InsufficientLiquidity"));
    assert_eq!(h.sent(), 0);
}

#[tokio::test]
async fn contract_errors_are_reported_before_anything_is_sent() {
    for (error, expected) in [
        (
            "HostError: Error(Contract, #4)",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "HostError: Error(Contract, #9)\nEvent log",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ("HostError: Error(Contract, #33)", StatusCode::CONFLICT),
    ] {
        let Some(h) = harness(Chain {
            invocation: Err(error),
            ..Chain::default()
        })
        .await
        else {
            return;
        };
        let (status, body) = h.deposit(100).await;
        assert_eq!(status, expected, "{body}");
        assert!(body["error"].as_str().unwrap().contains("Error(Contract"));
        assert_eq!(h.sent(), 0);
        let recorded: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM lending_transactions WHERE wallet_address=$1")
                .bind(wallet(&h.key))
                .fetch_one(&h.pool)
                .await
                .unwrap();
        assert_eq!(recorded, 0);
    }
}

#[tokio::test]
async fn a_paused_pool_accepts_no_writes() {
    let Some(h) = harness(Chain {
        is_paused: true,
        ..Chain::default()
    })
    .await
    else {
        return;
    };
    assert_eq!(h.deposit(100).await.0, StatusCode::CONFLICT);
    assert_eq!(h.withdraw(100).await.0, StatusCode::CONFLICT);
    assert_eq!(h.sent(), 0);
}

#[tokio::test]
async fn writes_must_match_the_callers_wallet_asset_and_amount() {
    let Some(h) = harness(Chain::default()).await else {
        return;
    };
    let stranger = SigningKey::generate(&mut rand::thread_rng());
    let cases = [
        (
            "0",
            signed_call("deposit", &h.key, ASSET, 0),
            StatusCode::BAD_REQUEST,
        ),
        (
            "-5",
            signed_call("deposit", &h.key, ASSET, 5),
            StatusCode::BAD_REQUEST,
        ),
        (
            "100",
            signed_call("deposit", &h.key, ASSET, 99),
            StatusCode::BAD_REQUEST,
        ),
        (
            "100",
            signed_call("deposit", &h.key, [6; 32], 100),
            StatusCode::BAD_REQUEST,
        ),
        (
            "100",
            signed_call("withdraw", &h.key, ASSET, 100),
            StatusCode::BAD_REQUEST,
        ),
        (
            "100",
            signed_call("deposit", &stranger, ASSET, 100),
            StatusCode::FORBIDDEN,
        ),
        ("100", String::new(), StatusCode::BAD_REQUEST),
    ];
    for (amount, xdr, expected) in cases {
        let (status, body) = h
            .write(
                "deposit",
                json!({ "amount": amount, "signed_transaction": xdr }),
            )
            .await;
        assert_eq!(status, expected, "{amount}: {body}");
    }
    assert_eq!(h.sent(), 0);

    let unsigned = Request::builder()
        .method("POST")
        .uri("/api/lending/deposit")
        .header("User-Agent", "InheritX-Test/1.0")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({ "amount": "1", "signed_transaction": "x" }).to_string(),
        ))
        .unwrap();
    assert_eq!(h.dispatch(unsigned).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_transaction_the_network_refused_can_be_sent_again() {
    let Some(h) = harness(Chain {
        send_status: "ERROR",
        transaction_status: "NOT_FOUND",
        ..Chain::default()
    })
    .await
    else {
        return;
    };
    let body = json!({
        "amount": "100",
        "signed_transaction": signed_call("deposit", &h.key, ASSET, 100),
    });
    let (status, response) = h.write("deposit", body.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");

    {
        let mut chain = h.chain.lock().unwrap();
        chain.send_status = "PENDING";
        chain.transaction_status = "SUCCESS";
    }
    let (status, response) = h.write("deposit", body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let history = h.position().await["deposit_history"].clone();
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["status"], "COMPLETED");
}
