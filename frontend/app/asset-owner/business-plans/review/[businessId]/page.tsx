"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { useParams, useRouter } from "next/navigation";
import { useWallet } from "@/context/WalletContext";
import {
  BusinessSuccessionConfiguration,
  signedBusinessRequest,
} from "@/app/lib/api/businessSuccession";

type Business = { id: string; name: string };
type Asset = { id: string; name: string };

export default function BusinessPlanReviewPage() {
  const params = useParams<{ businessId: string }>();
  const businessId = params.businessId;
  const router = useRouter();
  const { address, signMessage } = useWallet();
  const [draft, setDraft] = useState<BusinessSuccessionConfiguration | null>(null);
  const [business, setBusiness] = useState<Business | null>(null);
  const [assets, setAssets] = useState<Asset[]>([]);
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  const request = useCallback(
    <T,>(path: string, method: "GET" | "POST" | "DELETE", value?: unknown) => {
      if (!address) return Promise.reject(new Error("Connect the business owner wallet first."));
      return signedBusinessRequest<T>(address, signMessage, path, method, value);
    },
    [address, signMessage]
  );

  useEffect(() => {
    if (!address) return;
    let live = true;
    void Promise.all([
      request<BusinessSuccessionConfiguration>(
        `/api/businesses/${businessId}/succession-draft`,
        "GET"
      ),
      request<{ businesses?: Business[] }>("/api/business-access", "GET"),
      request<{ assets?: Asset[] }>(`/api/businesses/${businessId}/assets`, "GET"),
    ])
      .then(([saved, access, result]) => {
        if (!live) return;
        setDraft(saved);
        setBusiness(access.businesses?.find((item) => item.id === businessId) ?? null);
        setAssets(result.assets ?? []);
      })
      .catch((error: unknown) =>
        setMessage(error instanceof Error ? error.message : "Could not load the review.")
      );
    return () => {
      live = false;
    };
  }, [address, businessId, request]);

  const allocationTotal = useMemo(
    () => (draft?.successors ?? []).reduce((sum, successor) => sum + Number(successor.allocation || 0), 0),
    [draft]
  );
  const unresolved = useMemo(() => {
    const missing: string[] = [];
    if (!business) missing.push("Business ownership information could not be loaded.");
    if (!draft?.assets.length) missing.push("Select at least one eligible business asset.");
    if (!draft?.successors.length || draft.successors.some((item) => !item.name.trim() || !/.+@.+\..+/.test(item.email))) {
      missing.push("Add a name and valid email for every successor.");
    }
    if (allocationTotal !== 100) missing.push("Successor allocations must total 100%.");
    if (!draft?.condition) missing.push("Choose a succession condition.");
    if (!draft || draft.guardianCount < 1 || draft.guardianCount > 5) {
      missing.push("Choose between one and five guardian confirmations.");
    }
    return missing;
  }, [allocationTotal, business, draft]);

  async function submit() {
    if (!draft || unresolved.length || !confirmed) return;
    setBusy(true);
    setMessage("");
    try {
      const plan = await request<{ id: string }>(
        `/api/businesses/${businessId}/succession-plans`,
        "POST",
        draft
      );
      await request(`/api/businesses/${businessId}/succession-draft`, "DELETE");
      router.push(`/asset-owner/business-plans/${encodeURIComponent(plan.id)}`);
    } catch (error) {
      setMessage(error instanceof Error ? error.message : "Could not submit the reviewed plan.");
    } finally {
      setBusy(false);
    }
  }

  if (!address) {
    return <main className="mx-auto max-w-3xl p-6"><h1>Connect the owner wallet to review this plan.</h1></main>;
  }

  return (
    <main className="mx-auto max-w-4xl space-y-6 p-6 text-slate-100">
      <header>
        <p className="text-sm text-primary">Business succession</p>
        <h1 className="text-3xl font-semibold">Review your succession plan</h1>
        <p>Check each section before sending the plan for review. Submission does not transfer assets.</p>
      </header>
      {draft ? (
        <>
          <section className="rounded-lg bg-white/5 p-5">
            <div className="flex items-center justify-between">
              <h2 className="text-xl font-semibold">Business</h2>
              <a href={`/asset-owner/business-plans/new?businessId=${encodeURIComponent(businessId)}`}>Edit business and assets</a>
            </div>
            <p>{business?.name ?? "Business unavailable"}</p>
            <h3 className="mt-4 font-medium">Selected assets</h3>
            <ul>{draft.assets.map((id) => <li key={id}>{assets.find((item) => item.id === id)?.name ?? id}</li>)}</ul>
          </section>
          <section className="rounded-lg bg-white/5 p-5">
            <div className="flex items-center justify-between">
              <h2 className="text-xl font-semibold">Successors and allocations</h2>
              <a href={`/asset-owner/business-plans/new?businessId=${encodeURIComponent(businessId)}`}>Edit successors</a>
            </div>
            <ul>{draft.successors.map((item) => <li key={item.email}>{item.name} — {item.email} — {item.allocation}%</li>)}</ul>
            <p>Total allocation: {allocationTotal}%</p>
          </section>
          <section className="rounded-lg bg-white/5 p-5">
            <div className="flex items-center justify-between">
              <h2 className="text-xl font-semibold">Conditions and guardians</h2>
              <a href={`/asset-owner/business-plans/new?businessId=${encodeURIComponent(businessId)}`}>Edit conditions</a>
            </div>
            <p>Trigger: {draft.condition}</p>
            <p>Guardian confirmations required: {draft.guardianCount}</p>
          </section>
          <section className="rounded-lg border border-amber-400/40 bg-amber-400/10 p-5" aria-live="polite">
            <h2 className="font-semibold">Requirements to resolve</h2>
            {unresolved.length ? <ul>{unresolved.map((item) => <li key={item}>{item}</li>)}</ul> : <p>All required details are ready for submission.</p>}
          </section>
          <label className="flex gap-3">
            <input type="checkbox" checked={confirmed} onChange={(event) => setConfirmed(event.target.checked)} />
            I confirm this review matches the instructions for my business. I understand submission does not execute an asset transfer.
          </label>
          {message && <p role="status">{message}</p>}
          <div className="flex justify-between">
            <a href={`/asset-owner/business-plans/new?businessId=${encodeURIComponent(businessId)}`}>Return to editing</a>
            <button disabled={busy || unresolved.length > 0 || !confirmed} onClick={() => void submit()}>
              {busy ? "Submitting…" : "Submit reviewed plan"}
            </button>
          </div>
        </>
      ) : message ? <p role="alert">{message}</p> : <p>Loading plan draft…</p>}
    </main>
  );
}
