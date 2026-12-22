"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { StrKey } from "@stellar/stellar-sdk";
import { useWallet } from "@/context/WalletContext";

type Successor = { name: string; email: string; wallet: string; relationship: string; allocation: number };
type Draft = { businessId: string; assets: string[]; successors: Successor[]; condition: string; guardianCount: number };
const empty: Draft = { businessId: "", assets: [], successors: [{ name: "", email: "", wallet: "", relationship: "", allocation: 100 }], condition: "owner_death", guardianCount: 1 };
const steps = ["Business", "Assets", "Successors", "Allocations", "Conditions", "Review"];

export default function BusinessPlanWizardPage() {
  const { address, signMessage } = useWallet();
  const [step, setStep] = useState(0);
  const [draft, setDraft] = useState<Draft>(empty);
  const [businesses, setBusinesses] = useState<Array<{ id: string; name: string }>>([]);
  const [assets, setAssets] = useState<Array<{ id: string; name: string; can_remove?: boolean }>>([]);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const update = <K extends keyof Draft>(key: K, value: Draft[K]) => setDraft(current => ({ ...current, [key]: value }));

  const signedRequest = useCallback(async (path: string, method: string, value?: unknown) => {
    if (!address) throw new Error("Connect the business owner wallet first.");
    const timestamp = Math.floor(Date.now() / 1000);
    const body = value === undefined ? "" : JSON.stringify(value);
    const signed = await signMessage(`${timestamp}.${body}`);
    const response = await fetch(`${process.env.NEXT_PUBLIC_API_URL ?? ""}${path}`, { method, headers: { "Content-Type": "application/json", "X-Public-Key": Array.from(StrKey.decodeEd25519PublicKey(address), b => b.toString(16).padStart(2, "0")).join(""), "X-Timestamp": String(timestamp), "X-Signature": signed }, ...(value === undefined ? {} : { body }) });
    if (!response.ok) throw new Error(`Request failed (${response.status})`);
    return response.status === 204 ? null : response.json();
  }, [address, signMessage]);

  useEffect(() => {
    if (!address) return;
    let live = true;
    void signedRequest("/api/business-access", "GET").then(result => {
      if (live) setBusinesses((result?.businesses ?? []).map((b: { id: string; name: string }) => ({ id: b.id, name: b.name })));
    }).catch(error => setMessage(error.message));
    return () => { live = false; };
  }, [address, signedRequest]);

  useEffect(() => {
    if (!draft.businessId) return;
    let live = true;
    void signedRequest(`/api/businesses/${draft.businessId}/succession-draft`, "GET").then(saved => {
      if (live && saved) setDraft({ ...empty, ...saved });
    }).catch(() => undefined);
    return () => { live = false; };
  }, [draft.businessId, signedRequest]);

  useEffect(() => {
    if (!draft.businessId || !address) return;
    let live = true;
    void signedRequest(`/api/businesses/${draft.businessId}/assets`, "GET").then(result => {
      if (live) setAssets(result?.assets ?? []);
    }).catch(() => undefined);
    return () => { live = false; };
  }, [draft.businessId, address, signedRequest]);

  const allocationTotal = useMemo(() => draft.successors.reduce((sum, successor) => sum + Number(successor.allocation || 0), 0), [draft.successors]);
  const canContinue = step !== 0 ? step !== 2 || draft.successors.every(s => s.name.trim() && /.+@.+\..+/.test(s.email)) : Boolean(draft.businessId);

  async function save() {
    if (!draft.businessId) return;
    await signedRequest(`/api/businesses/${draft.businessId}/succession-draft`, "PUT", draft);
  }
  async function submit() {
    if (!address || !draft.businessId || !draft.successors.length || allocationTotal !== 100) return;
    setBusy(true); setMessage("");
    try {
      const plan = await signedRequest(`/api/businesses/${draft.businessId}/succession-plans`, "POST", draft);
      await signedRequest(`/api/businesses/${draft.businessId}/succession-draft`, "DELETE");
      setMessage(`Plan submitted for review (${plan.id}).`);
    } catch (error) { setMessage(error instanceof Error ? error.message : "Could not submit the plan."); }
    finally { setBusy(false); }
  }

  return <main className="mx-auto max-w-3xl space-y-6 p-6 text-slate-100">
    <header><p className="text-sm text-primary">Business succession</p><h1 className="text-3xl font-semibold">Create a succession plan</h1><p>Step {step + 1} of 6 · {steps[step]}</p></header>
    <nav aria-label="Progress" className="grid grid-cols-6 gap-2">{steps.map((name, index) => <span key={name} aria-current={step === index ? "step" : undefined} className={`rounded p-2 text-center text-xs ${index === step ? "bg-primary text-slate-950" : "bg-white/10"}`}>{index + 1}. {name}</span>)}</nav>
    {step === 0 && <label className="block">Registered business<select className="mt-2 w-full rounded bg-slate-900 p-3" value={draft.businessId} onChange={e => update("businessId", e.target.value)}><option value="">Select a business</option>{businesses.map(b => <option key={b.id} value={b.id}>{b.name}</option>)}</select></label>}
    {step === 1 && <section><h2>Select eligible assets</h2>{assets.map(asset => <label key={asset.id} className="block p-3"><input type="checkbox" disabled={asset.can_remove === false} checked={draft.assets.includes(asset.id)} onChange={e => update("assets", e.target.checked ? [...draft.assets, asset.id] : draft.assets.filter(id => id !== asset.id))}/> {asset.name}</label>)}</section>}
    {step === 2 && <section><h2>Designated successors</h2>{draft.successors.map((s, i) => <div key={i} className="grid gap-2 p-3"><input aria-label="Name" placeholder="Full name" value={s.name} onChange={e => update("successors", draft.successors.map((x, j) => j === i ? { ...x, name: e.target.value } : x))}/><input aria-label="Email" placeholder="Email" value={s.email} onChange={e => update("successors", draft.successors.map((x, j) => j === i ? { ...x, email: e.target.value } : x))}/><input aria-label="Wallet" placeholder="Wallet address (optional)" value={s.wallet} onChange={e => update("successors", draft.successors.map((x, j) => j === i ? { ...x, wallet: e.target.value } : x))}/><input aria-label="Relationship" placeholder="Relationship" value={s.relationship} onChange={e => update("successors", draft.successors.map((x, j) => j === i ? { ...x, relationship: e.target.value } : x))}/><button onClick={() => update("successors", draft.successors.filter((_, j) => i !== j))}>Remove</button></div>)}<button onClick={() => update("successors", [...draft.successors, { name: "", email: "", wallet: "", relationship: "", allocation: 0 }])}>Add successor</button></section>}
    {step === 3 && <section><h2>Asset allocations</h2>{draft.successors.map((s, i) => <label key={i} className="block p-2">{s.name || `Successor ${i + 1}`} % <input type="number" min="0" max="100" value={s.allocation} onChange={e => update("successors", draft.successors.map((x, j) => j === i ? { ...x, allocation: Number(e.target.value) } : x))}/></label>)}<p>Total: {allocationTotal}%</p></section>}
    {step === 4 && <section><h2>Succession conditions</h2><label>Trigger<select value={draft.condition} onChange={e => update("condition", e.target.value)}><option value="owner_death">Owner death</option><option value="incapacity">Incapacity</option><option value="manual">Owner initiated</option></select></label><label className="ml-4">Guardians required <input type="number" min="1" max="5" value={draft.guardianCount} onChange={e => update("guardianCount", Number(e.target.value))}/></label></section>}
    {step === 5 && <section><h2>Review</h2><p>Business: {businesses.find(b => b.id === draft.businessId)?.name}</p><p>Assets selected: {draft.assets.length}</p><p>Successors: {draft.successors.map(s => `${s.name} (${s.allocation}%)`).join(", ")}</p><p>Condition: {draft.condition}; guardian approvals: {draft.guardianCount}</p>{allocationTotal !== 100 && <p role="alert">Allocations must total 100%.</p>}</section>}
    {message && <p role="status">{message}</p>}
    <footer className="flex justify-between"><button disabled={step === 0} onClick={() => setStep(step - 1)}>Back</button><button onClick={() => void save().then(() => setMessage("Draft saved."))}>Save draft</button>{step < 5 ? <button disabled={!canContinue} onClick={() => setStep(step + 1)}>Continue</button> : <button disabled={busy || allocationTotal !== 100} onClick={() => void submit()}>{busy ? "Submitting…" : "Submit plan"}</button>}</footer>
  </main>;
}
