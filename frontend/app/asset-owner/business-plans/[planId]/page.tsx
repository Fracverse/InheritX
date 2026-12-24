"use client";

import { useCallback, useEffect, useState } from "react";
import { useParams } from "next/navigation";
import { useWallet } from "@/context/WalletContext";
import {
  BusinessSuccessionPlan,
  signedBusinessRequest,
} from "@/app/lib/api/businessSuccession";

export default function BusinessSuccessionPlanDetailsPage() {
  const { planId } = useParams<{ planId: string }>();
  const { address, signMessage } = useWallet();
  const [plan, setPlan] = useState<BusinessSuccessionPlan | null>(null);
  const [message, setMessage] = useState("");

  const load = useCallback(async () => {
    if (!address) return;
    try {
      const result = await signedBusinessRequest<BusinessSuccessionPlan>(
        address,
        signMessage,
        `/api/business-succession-plans/${encodeURIComponent(planId)}`,
        "GET"
      );
      setPlan(result);
      setMessage("");
    } catch (error) {
      setMessage(error instanceof Error ? error.message : "Could not load this plan.");
    }
  }, [address, planId, signMessage]);

  useEffect(() => {
    void load();
  }, [load]);

  if (!address) {
    return <main className="mx-auto max-w-4xl p-6"><h1>Connect the plan owner wallet to view this plan.</h1></main>;
  }
  if (!plan) {
    return <main className="mx-auto max-w-4xl space-y-3 p-6"><h1>Business succession plan</h1>{message ? <p role="alert">{message}</p> : <p>Loading plan…</p>}</main>;
  }

  const configuration = plan.configuration;
  const transactionHash = configuration.transaction_hash ?? null;
  const network = configuration.network === "public" ? "public" : "testnet";
  const explorerUrl = transactionHash
    ? `https://stellar.expert/explorer/${network}/tx/${encodeURIComponent(transactionHash)}`
    : null;

  return (
    <main className="mx-auto max-w-4xl space-y-6 p-6 text-slate-100">
      <header className="space-y-2">
        <p className="text-sm text-primary">Business succession</p>
        <div className="flex items-center justify-between gap-4">
          <h1 className="text-3xl font-semibold">Plan details</h1>
          <span className="rounded-full bg-white/10 px-3 py-1" aria-label={`Plan status: ${plan.status}`}>{plan.status}</span>
        </div>
        <p>Plan ID: <code>{plan.id}</code></p>
      </header>

      <section className="rounded-lg bg-white/5 p-5">
        <h2 className="text-xl font-semibold">Business and assets</h2>
        <p>Business reference: {plan.business_id}</p>
        <ul>{configuration.assets.map((id) => <li key={id}>{id}</li>)}</ul>
      </section>

      <section className="rounded-lg bg-white/5 p-5">
        <h2 className="text-xl font-semibold">Successors and allocations</h2>
        <ul className="space-y-2">
          {configuration.successors.map((successor) => (
            <li key={successor.email}>
              <strong>{successor.name}</strong> — {successor.email} — {successor.allocation}%
              {successor.relationship ? ` — ${successor.relationship}` : ""}
            </li>
          ))}
        </ul>
      </section>

      <section className="rounded-lg bg-white/5 p-5">
        <h2 className="text-xl font-semibold">Conditions and guardians</h2>
        <p>Trigger condition: {configuration.condition}</p>
        <p>Guardian confirmations required: {configuration.guardianCount}</p>
      </section>

      <section className="rounded-lg bg-white/5 p-5">
        <h2 className="text-xl font-semibold">Plan history</h2>
        <p>Submitted: {new Date(plan.created_at).toLocaleString()}</p>
        <p>Last updated: {new Date(plan.updated_at).toLocaleString()}</p>
        {explorerUrl ? <p>Transaction: <a href={explorerUrl} target="_blank" rel="noreferrer">View on Stellar Expert</a></p> : <p>No Soroban transaction has been recorded for this plan.</p>}
      </section>

      <section className="rounded-lg border border-primary/40 p-5">
        <h2 className="font-semibold">Available action</h2>
        {plan.status === "submitted" ? <p>This plan is awaiting review. It has not been activated and no assets have transferred.</p> : plan.status === "active" ? <p>This plan is active. Trigger eligibility does not mean an asset transfer has completed.</p> : <p>No actions are available for a {plan.status} plan.</p>}
      </section>
      {message && <p role="status">{message}</p>}
      <button onClick={() => void load()}>Refresh plan status</button>
    </main>
  );
}
