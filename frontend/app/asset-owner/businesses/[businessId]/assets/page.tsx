"use client";

import { FormEvent, useCallback, useEffect, useState } from "react";
import { useParams } from "next/navigation";
import { useWallet } from "@/context/WalletContext";
import { businessAssetsAPI, type BusinessAsset } from "@/app/lib/api/businessAssets";

export default function BusinessAssetsPage() {
  const { businessId } = useParams<{ businessId: string }>();
  const { address, signMessage } = useWallet();
  const signer = address ? { address, signMessage } : null;
  const [assets, setAssets] = useState<BusinessAsset[]>([]);
  const [name, setName] = useState("");
  const [category, setCategory] = useState("shares");
  const [description, setDescription] = useState("");
  const [owner, setOwner] = useState("");
  const [share, setShare] = useState("");
  const [value, setValue] = useState("");
  const [currency, setCurrency] = useState("USD");
  const [busy, setBusy] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [error, setError] = useState("");

  const refresh = useCallback(async () => {
    if (!signer) return;
    setAssets(await businessAssetsAPI.listBusinessAssets(businessId, signer));
  }, [businessId, signer?.address]);

  useEffect(() => { void refresh().catch((e: unknown) => setError(e instanceof Error ? e.message : "Unable to load assets")); }, [refresh]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!signer || !name.trim()) return;
    setBusy(true); setError("");
    try {
      const input = {
        name: name.trim(), category, description: description.trim(),
        declared_legal_owner: owner.trim() || null,
        ownership_share_bps: share ? Math.round(Number(share) * 100) : null,
        estimated_value: value || null, currency: value ? currency : null,
        ledger_type: "off_chain" as const, network: null, contract_address: null,
        transfer_restrictions: [],
      };
      if (editingId) await businessAssetsAPI.updateBusinessAsset(editingId, input, signer);
      else await businessAssetsAPI.createBusinessAsset(businessId, input, signer);
      setEditingId(null);
      setName(""); setDescription(""); setOwner(""); setShare(""); setValue("");
      await refresh();
    } catch (e) { setError(e instanceof Error ? e.message : "Unable to register asset"); }
    finally { setBusy(false); }
  }

  async function archive(assetId: string) {
    if (!signer || !window.confirm("Archive this business asset?")) return;
    try { await businessAssetsAPI.removeAsset(assetId, signer); await refresh(); }
    catch (e) { setError(e instanceof Error ? e.message : "Unable to archive asset"); }
  }

  async function upload(assetId: string, file?: File) {
    if (!signer || !file) return;
    setError("");
    try { await businessAssetsAPI.uploadDocument(assetId, file, signer); await refresh(); }
    catch (e) { setError(e instanceof Error ? e.message : "Unable to upload document"); }
  }

  return <main className="mx-auto max-w-5xl space-y-8 p-6 text-white">
    <header><p className="text-sm text-white/60">Business succession</p><h1 className="text-3xl font-semibold">Register business assets</h1><p className="mt-2 text-white/70">Record assets for succession planning. Registration does not establish legal title.</p></header>
    {!signer && <p role="status">Connect a wallet to manage business assets.</p>}
    {error && <p role="alert" className="rounded-lg border border-red-500/40 p-3 text-red-200">{error}</p>}
    <form onSubmit={submit} className="grid gap-4 rounded-2xl border border-white/10 bg-white/[0.03] p-5 md:grid-cols-2">
      <label>Asset name<input required maxLength={160} value={name} onChange={e=>setName(e.target.value)} className="mt-1 block w-full rounded border bg-black/20 p-2" /></label>
      <label>Category<select value={category} onChange={e=>setCategory(e.target.value)} className="mt-1 block w-full rounded border bg-slate-900 p-2"><option value="shares">Company shares</option><option value="funds">Funds</option><option value="digital">Digital assets</option><option value="equipment">Equipment</option><option value="property">Property</option><option value="intellectual_property">Intellectual property</option><option value="other">Other</option></select></label>
      <label className="md:col-span-2">Description<textarea maxLength={4000} value={description} onChange={e=>setDescription(e.target.value)} className="mt-1 block w-full rounded border bg-black/20 p-2" /></label>
      <label>Declared legal owner<input value={owner} onChange={e=>setOwner(e.target.value)} className="mt-1 block w-full rounded border bg-black/20 p-2" /></label>
      <label>Ownership percentage<input type="number" min="0" max="100" step="0.01" value={share} onChange={e=>setShare(e.target.value)} className="mt-1 block w-full rounded border bg-black/20 p-2" /></label>
      <label>Estimated value<input type="number" min="0" step="0.01" value={value} onChange={e=>setValue(e.target.value)} className="mt-1 block w-full rounded border bg-black/20 p-2" /></label>
      <label>Currency<input maxLength={3} value={currency} onChange={e=>setCurrency(e.target.value.toUpperCase())} className="mt-1 block w-full rounded border bg-black/20 p-2" /></label>
      <div className="flex gap-3 md:col-span-2"><button disabled={!signer || busy} className="rounded-lg bg-emerald-500 px-4 py-2 font-semibold text-black disabled:opacity-50">{busy ? "Saving…" : editingId ? "Save changes" : "Register asset"}</button>{editingId && <button type="button" onClick={()=>{setEditingId(null);setName("");setDescription("");setOwner("");setShare("");setValue("");}} className="rounded-lg border px-4 py-2">Cancel edit</button>}</div>
    </form>
    <section aria-labelledby="asset-list-heading"><h2 id="asset-list-heading" className="mb-3 text-xl font-semibold">Registered assets</h2>{assets.length === 0 ? <p className="text-white/60">No assets registered yet.</p> : <ul className="space-y-3">{assets.map(asset=><li key={asset.id} className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-white/10 p-4"><div><h3 className="font-medium">{asset.name}</h3><p className="text-sm text-white/60">{asset.category} · {asset.estimated_value ? `${asset.estimated_value} ${asset.currency}` : "Value not provided"}</p></div><div className="flex flex-wrap gap-2"><label className="cursor-pointer rounded border border-white/20 px-3 py-2 text-sm">Upload evidence<input type="file" accept="application/pdf,image/jpeg,image/png" className="sr-only" onChange={e=>void upload(asset.id,e.target.files?.[0])}/></label><button disabled={!asset.can_remove} onClick={()=>{setEditingId(asset.id);setName(asset.name);setCategory(asset.category);setDescription(asset.description);setOwner(asset.declared_legal_owner??"");setShare(asset.ownership_share_bps===null?"":String(asset.ownership_share_bps/100));setValue(asset.estimated_value??"");setCurrency(asset.currency??"USD");window.scrollTo({top:0,behavior:"smooth"});}} className="rounded border border-white/20 px-3 py-2 text-sm disabled:opacity-40">Edit</button><button onClick={()=>void archive(asset.id)} disabled={!asset.can_remove} className="rounded border border-white/20 px-3 py-2 text-sm disabled:opacity-40">Archive</button></div></li>)}</ul>}</section>
  </main>;
}
