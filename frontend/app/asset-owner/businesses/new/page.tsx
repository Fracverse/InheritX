"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { StrKey } from "@stellar/stellar-sdk";
import { ArrowLeft, Loader2, UploadCloud } from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import { getPlans } from "@/lib/api/dataSource";
import type { Plan } from "@/app/lib/api/plans";
import { apiClient } from "@/app/lib/api/client";
import { getBusinessAccess, uploadBusinessDocument, validateBusinessProfile } from "@/app/lib/api/businesses";

type BusinessDraft = {
  name: string; description: string; industry: string; registration_number: string;
  country: string; address: string; website: string; logo_url: string;
};
const initial: BusinessDraft = { name: "", description: "", industry: "", registration_number: "", country: "", address: "", website: "", logo_url: "" };

export default function NewBusinessPage() {
  const { address, isConnected, kit } = useWallet();
  const searchParams = useSearchParams();
  const editId = searchParams.get("id");
  const [draft, setDraft] = useState(initial);
  const [documents, setDocuments] = useState<string[]>([]);
  const [availablePlans, setAvailablePlans] = useState<Plan[]>([]);
  const [planIds, setPlanIds] = useState<string[]>([]);
  const [uploadingDocument, setUploadingDocument] = useState(false);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState("");
  const [createdId, setCreatedId] = useState<string | null>(null);
  useEffect(() => {
    if (!address) return;
    let cancelled = false;
    getPlans(address).then((plans) => { if (!cancelled) setAvailablePlans(plans); }).catch(() => { if (!cancelled) setAvailablePlans([]); });
    if (editId && kit) getBusinessAccess(kit, address).then((state) => {
      const business = state.businesses.find((item) => item.id === editId);
      if (!business || cancelled) return;
      setDraft({ name: business.name, description: business.description, industry: business.industry, registration_number: business.registration_number, country: business.country, address: business.address, website: business.website, logo_url: business.logo_url });
      setDocuments(business.registration_documents ?? []);
      setPlanIds(business.plan_ids ?? []);
      setCreatedId(business.id);
    }).catch((error) => { if (!cancelled) setMessage(error instanceof Error ? error.message : "Could not load this draft."); });
    return () => { cancelled = true; };
  }, [editId, address, kit]);
  const set = (key: keyof BusinessDraft, value: string) => setDraft((current) => ({ ...current, [key]: value }));
  const uploadRegistrationDocument = async (file?: File) => {
    if (!file) return;
    if (file.size > 10 * 1024 * 1024) { setMessage("Each registration document must be smaller than 10 MiB."); return; }
    setUploadingDocument(true);
    setMessage("");
    try {
      if (!address || !kit) throw new Error("Connect your wallet to upload registration documents.");
      const uploaded = await uploadBusinessDocument(kit, address, file);
      setDocuments((current) => [...current, uploaded.document_id]);
    } catch (error) {
      setMessage(error instanceof Error ? error.message : "Document upload failed.");
    } finally { setUploadingDocument(false); }
  };

  const submit = async (status: "draft" | "pending") => {
    setMessage("");
    if (!isConnected || !address || !kit) { setMessage("Connect your wallet to save this business profile."); return; }
    const validationErrors = validateBusinessProfile({ ...draft, registration_documents: documents });
    if (validationErrors.length) { setMessage(validationErrors.join(" ")); return; }
    setSaving(true);
    try {
      const wallet = kit as unknown as { signMessage?: (payload: string, options?: { address?: string }) => Promise<string | { signedMessage: string }> };
      if (!wallet.signMessage) throw new Error("This wallet does not support secure profile signing.");
      const signer = wallet.signMessage;
      const sign = async (payload: Uint8Array) => {
        const result = await signer(new TextDecoder().decode(payload), { address });
        const encoded = typeof result === "string" ? result : result.signedMessage;
        if (/^[0-9a-f]{128}$/i.test(encoded)) return encoded;
        return Array.from(Uint8Array.from(atob(encoded), (ch) => ch.charCodeAt(0)), (byte) => byte.toString(16).padStart(2, "0")).join("");
      };
      const publicKey = Array.from(StrKey.decodeEd25519PublicKey(address), (byte) => byte.toString(16).padStart(2, "0")).join("");
      apiClient.setSignatureAuth({ publicKey, sign });
      const payload = {
        ...draft, owner_name: address, registration_documents: documents, plan_ids: planIds, status,
      };
      const result = editId
        ? await apiClient.put<{ businesses: Array<{ id: string }> }>(`/api/businesses/${encodeURIComponent(editId)}`, payload, { retry: false })
        : await apiClient.post<{ businesses: Array<{ id: string }> }>("/api/businesses", payload, { retry: false });
      const id = editId ?? result.businesses?.at(-1)?.id;
      if (!id) throw new Error("The profile was saved, but the server did not return its identifier.");
      setCreatedId(id);
      setMessage(status === "draft" ? "Draft saved." : "Business profile submitted for verification.");
    } catch (error) {
      setMessage(error instanceof Error ? error.message : "Could not save the business profile.");
    } finally {
      apiClient.setSignatureAuth(null);
      setSaving(false);
    }
  };

  const inputClass = "mt-1 w-full rounded-xl border border-white/10 bg-[#0A0F11] px-3 py-2.5 text-sm text-white placeholder:text-slate-600 focus:border-[#33C5E0] focus:outline-none";
  return <main className="mx-auto max-w-3xl space-y-6 px-4 py-8 text-white">
    <Link href="/asset-owner" className="inline-flex items-center gap-2 text-sm text-slate-400 hover:text-white"><ArrowLeft size={16}/> Dashboard</Link>
    <header><p className="text-xs font-semibold uppercase tracking-widest text-[#33C5E0]">Business succession</p><h1 className="mt-2 text-2xl font-semibold">{editId ? "Edit business profile" : "Register a business"}</h1><p className="mt-1 text-sm text-slate-400">Save a draft and return later, or submit the profile for verification.</p></header>
    <form onSubmit={(event) => { event.preventDefault(); void submit("pending"); }} className="space-y-5 rounded-2xl border border-white/10 bg-white/[0.03] p-5">
      <div className="grid gap-4 sm:grid-cols-2">
        {([["name", "Business name *"], ["industry", "Industry *"], ["registration_number", "Registration number"], ["country", "Country of registration *"], ["address", "Business address"], ["website", "Website"], ["logo_url", "Logo URL"]] as const).map(([key,label]) => <label key={key} className="text-xs font-medium text-slate-400">{label}<input className={inputClass} value={draft[key]} onChange={(event) => set(key,event.target.value)} /></label>)}
        <label className="text-xs font-medium text-slate-400 sm:col-span-2">Description<textarea className={`${inputClass} min-h-24`} value={draft.description} onChange={(event) => set("description", event.target.value)} /></label>
      </div>
      <section className="rounded-xl border border-dashed border-white/15 p-4">
        <h2 className="text-sm font-semibold">Registration documents</h2><p className="mt-1 text-xs text-slate-500">Upload a PDF, PNG or JPEG (up to 10 MiB). Files are stored privately and can be opened by authorized business members.</p>
        <label className="mt-3 inline-flex cursor-pointer items-center gap-2 rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-200">{uploadingDocument ? <Loader2 className="animate-spin" size={14}/> : <UploadCloud size={14}/>} {uploadingDocument ? "Uploading…" : "Choose document"}<input className="sr-only" type="file" accept="application/pdf,image/png,image/jpeg" disabled={uploadingDocument} onChange={(event) => { void uploadRegistrationDocument(event.target.files?.[0]); event.currentTarget.value = ""; }} /></label>
        {documents.length > 0 && <ul className="mt-3 space-y-1 text-xs text-slate-400">{documents.map((doc,index) => <li key={`${doc}-${index}`}>Document {index + 1} · uploaded<button type="button" className="ml-3 text-red-300" onClick={() => setDocuments((current) => current.filter((_,i) => i !== index))}>Remove</button></li>)}</ul>}
      </section>
      <section className="rounded-xl border border-white/10 p-4"><h2 className="text-sm font-semibold">Linked succession plans</h2><p className="mt-1 text-xs text-slate-500">Choose plans owned by this wallet to show them on this business profile.</p>{availablePlans.length ? <div className="mt-3 grid gap-2 sm:grid-cols-2">{availablePlans.map((plan) => <label key={plan.id} className="flex items-center gap-2 rounded-lg border border-white/10 p-3 text-xs text-slate-300"><input type="checkbox" checked={planIds.includes(plan.id)} onChange={(event) => setPlanIds((current) => event.target.checked ? [...current, plan.id] : current.filter((id) => id !== plan.id))}/><span>{plan.title || `${plan.token_address ?? "USDC"} succession plan`}</span></label>)}</div> : <p className="mt-2 text-xs text-slate-500">Create a succession plan to link it to this business.</p>}</section>
      {message && <p role="status" className="rounded-lg bg-white/5 p-3 text-sm text-slate-300">{message} {createdId && <Link className="text-[#33C5E0] underline" href={`/asset-owner/businesses/${createdId}`}>View profile</Link>}</p>}
      <div className="flex flex-wrap justify-end gap-3"><button type="button" disabled={saving} onClick={() => void submit("draft")} className="rounded-xl border border-white/10 px-4 py-2.5 text-sm font-medium disabled:opacity-50">Save draft</button><button disabled={saving} className="inline-flex items-center gap-2 rounded-xl bg-[#33C5E0] px-4 py-2.5 text-sm font-semibold text-slate-950 disabled:opacity-50">{saving && <Loader2 className="animate-spin" size={15}/>}Submit profile</button></div>
    </form>
  </main>;
}
