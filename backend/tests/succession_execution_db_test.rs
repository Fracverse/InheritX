//! Succession execution against PostgreSQL and a mock Soroban RPC/Horizon.
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway database; otherwise these
//! skip, like the other DB suites.

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use inheritx_backend::stellar_submit::{SorobanConfig, StellarSubmitClient, TESTNET_PASSPHRASE};
use inheritx_backend::succession_execution::{self as execution, Execution, ExecutionError};
use inheritx_backend::DbManager;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stellar_xdr::{
    ContractId, ExtensionPoint, Hash, HostFunction, Limits, OperationBody, ReadXdr, ScAddress,
    ScMap, ScMapEntry, ScSymbol, ScVal, SorobanTransactionData, SorobanTransactionMeta,
    SorobanTransactionMetaExt, TransactionEnvelope, TransactionMeta, TransactionMetaV3, VecM,
    WriteXdr,
};
use uuid::Uuid;

/// How the network treats the next submission.
#[derive(Default, Clone, Copy, PartialEq)]
enum Network {
    #[default]
    Applies,
    /// Never included in a ledger.
    Pending,
    /// Included, and failed.
    Fails,
    /// Applied, but the response to `sendTransaction` is an RPC error.
    LosesResponse,
    /// `sendTransaction` errors and nothing happens.
    Down,
}

#[derive(Default)]
struct Chain {
    network: Network,
    triggered: bool,
    unreadable: bool,
    /// `(allocation_bps, is_claimed)`.
    beneficiaries: Vec<(u32, bool)>,
    basket_balance: Option<u64>,
    sent: Vec<String>,
    last_function: String,
}

type Shared = Arc<Mutex<Chain>>;

fn symbol(value: &str) -> ScVal {
    ScVal::Symbol(ScSymbol(value.try_into().unwrap()))
}

fn map(entries: Vec<(&str, ScVal)>) -> ScVal {
    let entries: Vec<_> = entries
        .into_iter()
        .map(|(key, val)| ScMapEntry {
            key: symbol(key),
            val,
        })
        .collect();
    ScVal::Map(Some(ScMap(entries.try_into().unwrap())))
}

fn list(values: Vec<ScVal>) -> ScVal {
    let values: VecM<ScVal> = values.try_into().unwrap();
    ScVal::Vec(Some(values.into()))
}

fn token(byte: u8) -> ScVal {
    ScVal::Address(ScAddress::Contract(ContractId(Hash([byte; 32]))))
}

async fn rpc(State(chain): State<Shared>, Json(body): Json<Value>) -> Json<Value> {
    let mut chain = chain.lock().unwrap();
    let result = match body["method"].as_str().unwrap() {
        "simulateTransaction" => {
            let envelope = TransactionEnvelope::from_xdr_base64(
                body["params"]["transaction"].as_str().unwrap(),
                Limits::none(),
            )
            .unwrap();
            let TransactionEnvelope::Tx(envelope) = envelope else {
                panic!("unexpected envelope")
            };
            let OperationBody::InvokeHostFunction(op) = &envelope.tx.operations[0].body else {
                panic!("unexpected operation")
            };
            let HostFunction::InvokeContract(call) = &op.host_function else {
                panic!("unexpected host function")
            };
            let function = call.function_name.0.to_string();
            chain.last_function = function.clone();
            let value = match function.as_str() {
                "get_inheritance_trigger" if chain.triggered => {
                    map(vec![("triggered_at", ScVal::U64(1))])
                }
                "get_plan_details" => map(vec![
                    (
                        "beneficiaries",
                        list(
                            chain
                                .beneficiaries
                                .iter()
                                .map(|&(bps, claimed)| {
                                    map(vec![
                                        ("allocation_bp", ScVal::U32(bps)),
                                        ("is_claimed", ScVal::Bool(claimed)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                    ("token", token(5)),
                ]),
                "get_basket_tokens" => {
                    list(chain.basket_balance.map(|_| token(6)).into_iter().collect())
                }
                "get_basket_balance" => ScVal::U64(chain.basket_balance.unwrap_or(0)),
                _ => ScVal::Void,
            };
            if chain.unreadable {
                json!({ "error": "unreadable" })
            } else {
                json!({
                    "transactionData": SorobanTransactionData::default()
                        .to_xdr_base64(Limits::none()).unwrap(),
                    "minResourceFee": "100",
                    "results": [{ "auth": [], "xdr": value.to_xdr_base64(Limits::none()).unwrap() }],
                })
            }
        }
        "sendTransaction" => {
            let function = chain.last_function.clone();
            chain.sent.push(function);
            if matches!(chain.network, Network::Applies | Network::LosesResponse) {
                chain.triggered = true;
            }
            if matches!(chain.network, Network::LosesResponse | Network::Down) {
                return Json(json!({ "jsonrpc": "2.0", "id": 1,
                    "error": { "code": -1, "message": "boom" } }));
            }
            json!({ "status": "PENDING" })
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
                    return_value: ScVal::Void,
                    diagnostic_events: VecM::default(),
                }),
            });
            let status = match chain.network {
                Network::Pending => "NOT_FOUND",
                Network::Fails => "FAILED",
                _ => "SUCCESS",
            };
            json!({ "status": status, "oldestLedgerCloseTime": "0",
                "resultMetaXdr": meta.to_xdr_base64(Limits::none()).unwrap() })
        }
        other => panic!("unexpected RPC method {other}"),
    };
    Json(json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
}

struct Harness {
    db: PgPool,
    client: StellarSubmitClient,
    chain: Shared,
    plan: Uuid,
}

impl Harness {
    /// A plan past its inactivity deadline, with a 60/40 allocation on-chain.
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
            eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
            return None;
        };
        let db = PgPool::connect(&url).await.unwrap();
        DbManager::run_migrations(&db).await.unwrap();

        let chain = Arc::new(Mutex::new(Chain {
            beneficiaries: vec![(6_000, false), (4_000, false)],
            ..Chain::default()
        }));
        let server = Router::new()
            .route("/", post(rpc))
            .route(
                "/accounts/{id}",
                get(|| async { Json(json!({ "sequence": "1" })) }),
            )
            .with_state(chain.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let client = StellarSubmitClient::new(url.clone())
            .with_soroban(SorobanConfig {
                rpc_url: url,
                contract_id: stellar_strkey::Contract([2; 32]).to_string(),
                network_passphrase: TESTNET_PASSPHRASE.to_string(),
                signer_secret: stellar_strkey::ed25519::PrivateKey([3; 32]).to_string(),
                poll_interval: Duration::from_millis(10),
                poll_timeout: Duration::from_millis(50),
            })
            .unwrap();

        let onchain_id = (Uuid::new_v4().as_u128() >> 66) as i64;
        let plan = sqlx::query_scalar(
            "INSERT INTO plans (owner_address, token_address, amount, grace_period, \
             grace_period_seconds, last_ping, is_active, status, onchain_plan_id) \
             VALUES ('TEST_EXECUTION', 'TOKEN', 1000, 1, 1, $1, true, 'ACTIVE', $2) RETURNING id",
        )
        .bind(chrono::Utc::now().timestamp() - 10_000)
        .bind(onchain_id)
        .fetch_one(&db)
        .await
        .unwrap();
        Some(Self {
            db,
            client,
            chain,
            plan,
        })
    }

    async fn execute(&self) -> Result<Execution, ExecutionError> {
        execution::execute(&self.db, &self.client, self.plan).await
    }

    async fn reconcile(&self) -> Execution {
        execution::reconcile(&self.db, &self.client, self.plan)
            .await
            .unwrap()
    }

    fn chain(&self) -> std::sync::MutexGuard<'_, Chain> {
        self.chain.lock().unwrap()
    }

    async fn sql(&self, query: &str) {
        sqlx::query(query)
            .bind(self.plan)
            .execute(&self.db)
            .await
            .unwrap();
    }

    async fn plan_status(&self) -> String {
        sqlx::query_scalar("SELECT status FROM plans WHERE id = $1")
            .bind(self.plan)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

macro_rules! harness {
    () => {
        match Harness::new().await {
            Some(h) => h,
            None => return,
        }
    };
}

fn statuses(execution: &Execution) -> Vec<&str> {
    execution.assets.iter().map(|a| a.status.as_str()).collect()
}

#[tokio::test]
async fn nothing_is_submitted_unless_conditions_are_met() {
    let h = harness!();
    let recent = "UPDATE plans SET last_ping = EXTRACT(EPOCH FROM NOW())::bigint WHERE id = $1";
    for (change, undo) in [
        (recent, "UPDATE plans SET last_ping = 0 WHERE id = $1"),
        (
            "UPDATE plans SET is_paused = true WHERE id = $1",
            "UPDATE plans SET is_paused = false WHERE id = $1",
        ),
        (
            "UPDATE plans SET is_active = false WHERE id = $1",
            "UPDATE plans SET is_active = true WHERE id = $1",
        ),
    ] {
        h.sql(change).await;
        assert!(
            matches!(h.execute().await, Err(ExecutionError::NotEligible(_))),
            "{change}"
        );
        h.sql(undo).await;
    }
    h.chain().beneficiaries = vec![(6_000, false)];
    assert!(matches!(
        h.execute().await,
        Err(ExecutionError::NotEligible(_))
    ));
    h.chain().unreadable = true;
    assert!(matches!(h.execute().await, Err(ExecutionError::Chain(_))));
    assert!(h.chain().sent.is_empty());
    assert_eq!(h.plan_status().await, "ACTIVE");
}

#[tokio::test]
async fn guardian_approvals_allow_execution_before_the_deadline() {
    let h = harness!();
    h.sql("UPDATE plans SET last_ping = EXTRACT(EPOCH FROM NOW())::bigint WHERE id = $1")
        .await;
    for byte in [8u8, 9] {
        assert!(matches!(
            h.execute().await,
            Err(ExecutionError::NotEligible(_))
        ));
        sqlx::query(
            "INSERT INTO guardian_signatures (plan_id, guardian_address, signature, message) \
             VALUES ($1, $2, 'sig', 'msg')",
        )
        .bind(h.plan)
        .bind(stellar_strkey::ed25519::PublicKey([byte; 32]).to_string())
        .execute(&h.db)
        .await
        .unwrap();
    }
    assert_eq!(h.execute().await.unwrap().status, "AWAITING_CLAIMS");
    assert_eq!(h.chain().sent, ["guardian_emergency_trigger"]);
}

#[tokio::test]
async fn duplicate_requests_submit_once() {
    let h = harness!();
    let (a, b) = tokio::join!(h.execute(), h.execute());
    assert!(a.is_ok() || b.is_ok());
    for result in [a, b] {
        assert!(matches!(result, Ok(_) | Err(ExecutionError::InProgress)));
    }
    h.execute().await.unwrap();
    assert_eq!(h.chain().sent.len(), 1);
    assert_eq!(h.plan_status().await, "TRIGGERED");
}

#[tokio::test]
async fn a_claim_held_by_the_watchdog_is_respected() {
    let h = harness!();
    h.sql("UPDATE plans SET status = 'TRIGGERING', trigger_started_at = NOW() WHERE id = $1")
        .await;
    assert!(matches!(h.execute().await, Err(ExecutionError::InProgress)));
    assert!(h.chain().sent.is_empty());
}

#[tokio::test]
async fn a_pending_transaction_is_not_resubmitted_until_it_expires() {
    let h = harness!();
    h.chain().network = Network::Pending;
    let first = h.execute().await.unwrap();
    assert_eq!(first.status, "SUBMITTED");
    assert!(first.tx_hash.is_some());
    assert_eq!(h.execute().await.unwrap().status, "SUBMITTED");
    assert_eq!(h.chain().sent.len(), 1);

    h.sql("UPDATE succession_executions SET submitted_at = NOW() - INTERVAL '1 hour' WHERE plan_id = $1")
        .await;
    assert_eq!(h.execute().await.unwrap().status, "SUBMITTED");
    assert_eq!(h.chain().sent.len(), 2);

    h.chain().triggered = true;
    assert_eq!(h.reconcile().await.status, "AWAITING_CLAIMS");
}

#[tokio::test]
async fn a_lost_response_is_resolved_from_the_chain() {
    let h = harness!();
    h.chain().network = Network::LosesResponse;
    let result = h.execute().await.unwrap();
    assert_eq!(result.status, "AWAITING_CLAIMS");
    assert_eq!(result.last_error, None);
    assert_eq!(h.chain().sent.len(), 1);
}

#[tokio::test]
async fn transient_errors_are_retried_and_a_later_request_can_recover() {
    let h = harness!();
    h.chain().network = Network::Down;
    let failed = h.execute().await.unwrap();
    assert_eq!(failed.status, "TRIGGER_FAILED");
    assert_eq!(failed.attempts, 3);
    assert_eq!(h.plan_status().await, "TRIGGER_FAILED");

    h.chain().network = Network::Applies;
    let recovered = h.execute().await.unwrap();
    assert_eq!(recovered.status, "AWAITING_CLAIMS");
    assert_eq!(recovered.attempts, 4);
}

#[tokio::test]
async fn an_on_chain_failure_is_not_reported_as_triggered() {
    let h = harness!();
    h.chain().network = Network::Fails;
    let result = h.execute().await.unwrap();
    assert_eq!(result.status, "TRIGGER_FAILED");
    assert!(result.assets.is_empty());
    assert_eq!(result.confirmed_at, None);
}

#[tokio::test]
async fn each_asset_follows_contract_state() {
    let h = harness!();
    h.chain().basket_balance = Some(500);
    let start = h.execute().await.unwrap();
    assert_eq!(statuses(&start), ["PENDING", "PENDING", "PENDING"]);

    h.chain().beneficiaries[0].1 = true;
    let partial = h.reconcile().await;
    assert_eq!(partial.status, "AWAITING_CLAIMS");
    assert_eq!(
        partial
            .assets
            .iter()
            .filter(|a| a.status == "COMPLETED")
            .count(),
        1
    );

    h.chain().beneficiaries[1].1 = true;
    assert_eq!(
        h.reconcile().await.status,
        "AWAITING_CLAIMS",
        "basket still held"
    );
    h.chain().basket_balance = Some(0);
    let done = h.reconcile().await;
    assert_eq!(done.status, "COMPLETED");
    assert_eq!(statuses(&done), ["COMPLETED", "COMPLETED", "COMPLETED"]);
}

#[tokio::test]
async fn a_failed_payout_stays_distinct_from_completed_transfers() {
    let h = harness!();
    h.execute().await.unwrap();
    h.chain().beneficiaries = vec![(6_000, true), (4_000, true)];
    h.sql(
        "INSERT INTO payouts (plan_id, beneficiary_address, amount, payout_type, status, failure_reason) \
         VALUES ($1, 'G', 400, 'fiat', 'failed', 'bank rejected')",
    )
    .await;
    let result = h.reconcile().await;
    assert_eq!(result.status, "PARTIALLY_FAILED");
    assert_eq!(statuses(&result), ["COMPLETED", "COMPLETED", "FAILED"]);
    assert_eq!(
        result.assets[2].failure_reason.as_deref(),
        Some("bank rejected")
    );

    // A retried payout that is only `processing` keeps the execution open.
    h.sql("UPDATE payouts SET status = 'processing' WHERE plan_id = $1")
        .await;
    assert_eq!(h.reconcile().await.status, "AWAITING_CLAIMS");
}
