"use client";

import type { ReactNode } from "react";
import { CheckCircle2, Circle, ExternalLink, Loader2, MinusCircle, XCircle } from "lucide-react";
import type {
  ExecutionFailure,
  ExecutionStageState,
  ExecutionStatus,
  ExecutionTransfer,
  TransferState,
} from "@/app/lib/api/plans";
import { stellarExpertTxUrl } from "@/app/lib/stellar/network";
import { formatAddress } from "@/util/address";

const SUPPORT_EMAIL = "support@inheritx.com";

const STAGE: Record<
  ExecutionStageState,
  { label: string; icon: typeof Circle; text: string; badge: string }
> = {
  pending: {
    label: "Pending",
    icon: Circle,
    text: "text-slate-500",
    badge: "bg-slate-500/10 text-slate-400 border-slate-500/20",
  },
  in_progress: {
    label: "In progress",
    icon: Loader2,
    text: "text-yellow-400",
    badge: "bg-yellow-500/10 text-yellow-400 border-yellow-500/20",
  },
  completed: {
    label: "Completed",
    icon: CheckCircle2,
    text: "text-emerald-400",
    badge: "bg-emerald-500/10 text-emerald-400 border-emerald-500/20",
  },
  failed: {
    label: "Failed",
    icon: XCircle,
    text: "text-red-400",
    badge: "bg-red-500/10 text-red-400 border-red-500/20",
  },
  skipped: {
    label: "Not needed",
    icon: MinusCircle,
    text: "text-slate-600",
    badge: "bg-white/5 text-slate-500 border-white/10",
  },
};

const OVERALL: Record<ExecutionStatus["overall"], { title: string; state: ExecutionStageState }> = {
  monitoring: { title: "Execution has not started", state: "pending" },
  in_progress: { title: "Execution is in progress", state: "in_progress" },
  completed: { title: "All transfers are confirmed", state: "completed" },
  failed: { title: "Execution needs attention", state: "failed" },
  cancelled: { title: "This plan was cancelled", state: "skipped" },
};

const TRANSFER: Record<TransferState, { label: string; stage: ExecutionStageState }> = {
  pending: { label: "Pending", stage: "pending" },
  processing: { label: "Processing", stage: "in_progress" },
  awaiting_confirmation: { label: "Awaiting confirmation", stage: "in_progress" },
  confirmed: { label: "Completed", stage: "completed" },
  failed: { label: "Failed", stage: "failed" },
};

const RETRY: Record<ExecutionFailure["retry"], string> = {
  automatic: "InheritX will retry this automatically. You do not need to do anything.",
  manual: "The plan owner or guardians can submit the trigger again.",
  support: "This will not be retried automatically.",
};

/** Never call a transfer complete unless the evidence for it is present. */
export function displayedTransferState(transfer: ExecutionTransfer): TransferState {
  if (
    transfer.state === "confirmed" &&
    !(transfer.transaction_reference && transfer.confirmed_at)
  ) {
    return "awaiting_confirmation";
  }
  return transfer.state;
}

/** Groups digits on the string itself: amounts can exceed Number's precision. */
function formatAmount(amount: string): string {
  const [whole, fraction] = amount.split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return fraction ? `${grouped}.${fraction}` : grouped;
}

const isZero = (amount: string) => /^0*(\.0*)?$/.test(amount);

function formatDuration(seconds: number): string {
  const days = Math.floor(seconds / 86_400);
  const hours = Math.floor((seconds % 86_400) / 3_600);
  const minutes = Math.floor((seconds % 3_600) / 60);
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  return minutes > 0 ? `${minutes}m` : "less than a minute";
}

const formatTime = (iso: string) =>
  new Date(iso).toLocaleString("en-GB", { dateStyle: "medium", timeStyle: "short" });

function Badge({ state, label }: { state: ExecutionStageState; label?: string }) {
  return (
    <span
      className={`inline-flex flex-shrink-0 items-center px-2 py-0.5 rounded-lg text-[11px] font-semibold border ${STAGE[state].badge}`}
    >
      {label ?? STAGE[state].label}
    </span>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section
      aria-label={title}
      className="rounded-2xl bg-white/[0.03] border border-white/[0.08] p-5"
    >
      <h2 className="text-sm font-semibold text-white mb-3">{title}</h2>
      {children}
    </section>
  );
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex items-start justify-between gap-4 py-2.5 border-b border-white/5 last:border-0">
      <span className="text-xs text-slate-500 flex-shrink-0">{label}</span>
      <span className="text-xs text-slate-200 text-right min-w-0 break-words">{children}</span>
    </div>
  );
}

function Reference({ value, onChain }: { value: string; onChain: boolean }) {
  if (!onChain || !/^[0-9a-f]{64}$/i.test(value)) {
    return <span className="font-mono break-all">{value}</span>;
  }
  return (
    <a
      href={stellarExpertTxUrl(value)}
      target="_blank"
      rel="noopener noreferrer"
      className="font-mono text-[#33C5E0] hover:underline break-all"
    >
      {value} <ExternalLink size={11} className="inline" aria-label="(opens in a new tab)" />
    </a>
  );
}

function FailureNotice({ failure, subject }: { failure: ExecutionFailure; subject: string }) {
  return (
    <div className="mt-3 p-3 rounded-xl bg-red-500/10 border border-red-500/20 text-xs space-y-1">
      <p className="font-semibold text-red-300">{failure.explanation}</p>
      <p className="text-slate-300">{failure.action}</p>
      <p className="text-slate-400">
        {RETRY[failure.retry]}{" "}
        {failure.retry === "support" && (
          <a
            href={`mailto:${SUPPORT_EMAIL}?subject=${encodeURIComponent(subject)}`}
            className="text-[#33C5E0] hover:underline"
          >
            Contact support
          </a>
        )}
      </p>
    </div>
  );
}

function TransferCard({ transfer, planId }: { transfer: ExecutionTransfer; planId: string }) {
  const state = displayedTransferState(transfer);
  const { label, stage } = TRANSFER[state];
  return (
    <li className="p-3 rounded-xl bg-white/[0.03] border border-white/5">
      <div className="flex items-center justify-between gap-3 mb-1">
        <span className="text-sm font-semibold text-white break-all">
          {formatAmount(transfer.amount)}
        </span>
        <Badge state={stage} label={label} />
      </div>
      <Row label="Beneficiary">
        <span className="font-mono" title={transfer.beneficiary_address}>
          {formatAddress(transfer.beneficiary_address)}
        </span>
      </Row>
      <Row label="Method">{transfer.payout_type === "fiat" ? "Bank payout" : "Wallet transfer"}</Row>
      <Row label="Transaction reference">
        {transfer.transaction_reference ? (
          <Reference
            value={transfer.transaction_reference}
            onChain={transfer.payout_type === "crypto"}
          />
        ) : (
          "Not available yet"
        )}
      </Row>
      {state === "confirmed" && transfer.confirmed_at && (
        <Row label="Confirmed">{formatTime(transfer.confirmed_at)}</Row>
      )}
      <Row label="Transfer ID">
        <span className="font-mono break-all">{transfer.id}</span>
      </Row>
      {transfer.failure && (
        <FailureNotice
          failure={transfer.failure}
          subject={`Failed transfer ${transfer.id} (plan ${planId})`}
        />
      )}
    </li>
  );
}

export function ExecutionStatusView({ status }: { status: ExecutionStatus }) {
  const { grace_period: grace, approvals, transaction } = status;
  const unconfirmed = status.transfers.some((t) => displayedTransferState(t) !== "confirmed");
  // The same guard as for single transfers, applied to the page and stage totals.
  const guard = (state: ExecutionStageState) =>
    state === "completed" && (unconfirmed || status.transfers.length === 0) ? "in_progress" : state;
  const overall =
    OVERALL[
      status.overall === "completed" && guard("completed") !== "completed"
        ? "in_progress"
        : status.overall
    ];
  const transactionLabel = transaction.confirmed
    ? "Confirmed"
    : transaction.failure
      ? "Failed"
      : status.stages.find((s) => s.id === "execution")?.state === "in_progress"
        ? "Awaiting confirmation"
        : "Not submitted";

  return (
    <>
      <div
        role="status"
        className="flex items-center justify-between gap-3 rounded-2xl bg-white/[0.03] border border-white/[0.08] p-5"
      >
        <div>
          <p className="text-base font-semibold text-white">{overall.title}</p>
          <p className="text-xs text-slate-500 mt-0.5">Updated {formatTime(status.generated_at)}</p>
        </div>
        <Badge state={overall.state} />
      </div>

      <Section title="Stages">
        <ol className="space-y-4">
          {status.stages.map((stage) => {
            const state = stage.id === "transfers" ? guard(stage.state) : stage.state;
            const { icon: Icon, text } = STAGE[state];
            return (
              <li key={stage.id} className="flex items-start gap-3">
                <Icon size={18} className={`flex-shrink-0 mt-0.5 ${text}`} aria-hidden="true" />
                <div className="flex-1 min-w-0">
                  <p className="text-sm font-medium text-slate-200">{stage.label}</p>
                  <p className="text-xs text-slate-500 mt-0.5">{stage.detail}</p>
                </div>
                <Badge state={state} />
              </li>
            );
          })}
        </ol>
      </Section>

      <Section title="Grace period">
        <Row label="Length">{formatDuration(grace.duration_seconds)}</Row>
        {grace.ends_at && (
          <Row label={grace.remaining_seconds > 0 ? "Ends" : "Ended"}>
            {formatTime(grace.ends_at)}
          </Row>
        )}
        {grace.remaining_seconds > 0 && (
          <Row label="Time remaining">{formatDuration(grace.remaining_seconds)}</Row>
        )}
      </Section>

      <Section title="Approvals">
        <Row label="Guardian approvals">
          {approvals.guardians.collected} of {approvals.guardians.required} collected
        </Row>
        {approvals.emergency_requests.map((request) => (
          <Row key={request.request_id} label={`Emergency request, ${formatTime(request.created_at)}`}>
            {request.collected} of {request.required} collected, {request.outstanding} outstanding
          </Row>
        ))}
      </Section>

      <Section title="Eligible assets">
        <ul className="space-y-3">
          {status.assets.map((asset) => (
            <li key={asset.token_address}>
              <div className="flex items-center justify-between gap-3 mb-1">
                <span className="text-xs font-mono text-[#33C5E0]" title={asset.token_address}>
                  {asset.token_address.length > 12
                    ? formatAddress(asset.token_address)
                    : asset.token_address}
                </span>
                <Badge
                  state={asset.eligible ? "completed" : "pending"}
                  label={asset.eligible ? "Eligible for transfer" : "Not eligible yet"}
                />
              </div>
              <Row label="Amount">{formatAmount(asset.amount)}</Row>
              {!isZero(asset.accrued_yield) && (
                <Row label="Accrued yield">{formatAmount(asset.accrued_yield)}</Row>
              )}
              {!isZero(asset.outstanding_loaned) && (
                <Row label="Still lent out">
                  {formatAmount(asset.outstanding_loaned)} (must be recalled before transfer)
                </Row>
              )}
            </li>
          ))}
        </ul>
      </Section>

      <Section title="Execution transaction">
        <Row label="Status">{transactionLabel}</Row>
        <Row label="Transaction reference">
          {transaction.hash ? <Reference value={transaction.hash} onChain /> : "Not available yet"}
        </Row>
        {transaction.started_at && <Row label="Started">{formatTime(transaction.started_at)}</Row>}
        {transaction.attempts > 0 && <Row label="Attempts">{transaction.attempts}</Row>}
        {transaction.failure && (
          <FailureNotice
            failure={transaction.failure}
            subject={`Failed execution (plan ${status.plan_id})`}
          />
        )}
      </Section>

      <Section title="Transfers">
        {status.transfers.length === 0 ? (
          <p className="text-xs text-slate-500">
            No transfers yet. They appear here once a beneficiary claims the plan.
          </p>
        ) : (
          <ul className="space-y-3">
            {status.transfers.map((transfer) => (
              <TransferCard key={transfer.id} transfer={transfer} planId={status.plan_id} />
            ))}
          </ul>
        )}
      </Section>
    </>
  );
}
