"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { StrKey } from "@stellar/stellar-sdk";
import { ArrowLeft, Building2, ExternalLink, Loader2 } from "lucide-react";
import { useParams } from "next/navigation";
import { useWallet } from "@/context/WalletContext";
import { apiClient } from "@/app/lib/api/client";
import { openBusinessDocument } from "@/app/lib/api/businesses";
import { getPlans } from "@/lib/api/dataSource";
import type { Plan } from "@/app/lib/api/plans";

type Business = { id: string; name: string; description: string; industry: string; registration_number: string; country: string; address: string; website: string; logo_url: string; registration_documents: string[]; plan_ids: string[]; status: string; created_at: string; your_role: string };
type AccessState = { businesses: Business[] };

export default function BusinessDetailsPage() {
  const params = useParams<{ businessId: string }>();
  const { address, isConnected, kit } = useWallet();
  const [business, setBusiness] = useState<Business | null>(null);
  const [plans, setPlans] = useState<Plan[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!address || !kit) return;
    setLoading(true);
    let cancelled = false;
    void (async () => {
      try {
        const wallet = kit as unknown as { signMessage?: (payload: string, options?: { address?: string }) => Promise<string | { signedMessage: string }> };
        if (!wallet.signMessage) throw new Error("This wallet does not support secure profile access.");
        const signer = wallet.signMessage;
        const sign = async (payload: Uint8Array) => {
          const result = await signer(new TextDecoder().decode(payload), { address });
          const encoded = typeof result === "string" ? result : result.signedMessage;
          if (/^[0-9a-f]{128}$/i.test(encoded)) return encoded;
          return Array.from(Uint8Array.from(atob(encoded), (ch) => ch.charCodeAt(0)), (byte) => byte.toString(16).padStart(2, "0")).join("");
        };
        const publicKey = Array.from(StrKey.decodeEd25519PublicKey(address), (byte) => byte.toString(16).padStart(2, "0")).join("");
        apiClient.setSignatureAuth({ publicKey, sign });
        const state = await apiClient.get<AccessState>("/api/business-access");
        const walletPlans = await getPlans(address);
        if (!cancelled) {
          const match = state.businesses?.find((item) => item.id === params.businessId);
          setBusiness(match ?? null);
          setPlans(walletPlans.filter((plan) => match?.plan_ids.includes(plan.id)));
          if (!match) setError("This business was not found or you do not have access to it.");
        }
      } catch (cause) {
        if (!cancelled) setError(cause instanceof Error ? cause.message : "Could not load this business profile.");
      } finally {
        apiClient.setSignatureAuth(null);
        if (!cancelled) setLoading(false);
      }
    })();
    return () => { cancelled = true; apiClient.setSignatureAuth(null); };
  }, [address, kit, params.businessId]);

  return <main className="mx-auto max-w-4xl space-y-6 px-4 py-8 text-white">
    <Link href="/asset-owner" className="inline-flex items-center gap-2 text-sm text-slate-400 hover:text-white"><ArrowLeft size={16}/> Dashboard</Link>
    {!isConnected ? <p className="rounded-xl border border-white/10 p-5 text-sm text-slate-300">Connect the wallet that owns this business to view its details.</p> : loading ? <div className="flex items-center gap-2 py-16 text-sm text-slate-400"><Loader2 className="animate-spin" size={18}/>Loading business profile…</div> : error ? <p role="alert" className="rounded-xl border border-red-500/20 bg-red-500/5 p-5 text-sm text-red-200">{error}</p> : business && <>
      <header className="rounded-2xl border border-[#33C5E0]/20 bg-gradient-to-br from-[#33C5E0]/10 to-white/[0.02] p-6">
        <div className="flex flex-wrap items-start justify-between gap-4"><div className="flex items-center gap-4"><span className="flex h-14 w-14 items-center justify-center rounded-xl bg-[#33C5E0]/10 text-[#33C5E0]"><Building2/></span><div><p className="text-xs font-semibold uppercase tracking-wider text-[#33C5E0]">Business profile</p><h1 className="mt-1 text-2xl font-semibold">{business.name}</h1><p className="mt-1 text-sm text-slate-400">Created {new Date(business.created_at).toLocaleDateString()}</p></div></div><div className="flex items-center gap-3"><span className="rounded-full border border-white/10 bg-white/5 px-3 py-1 text-xs capitalize text-slate-200">{business.status}</span><Link href={`/asset-owner/businesses/new?id=${encodeURIComponent(business.id)}`} className="rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-200 hover:bg-white/5">Edit profile</Link><Link href={`/asset-owner/businesses/${encodeURIComponent(business.id)}/verification`} className="rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-200 hover:bg-white/5">Ownership verification</Link></div></div>
        <p className="mt-5 max-w-3xl text-sm leading-6 text-slate-300">{business.description || "No business description provided."}</p>
      </header>
      <section className="rounded-2xl border border-white/10 bg-white/[0.03] p-5"><h2 className="text-sm font-semibold">Registration details</h2><dl className="mt-4 grid gap-4 sm:grid-cols-2">{([["Industry",business.industry],["Registration number",business.registration_number],["Country",business.country],["Address",business.address]] as const).map(([label,value]) => <div key={label}><dt className="text-xs text-slate-500">{label}</dt><dd className="mt-1 text-sm text-slate-200">{value || "Not provided"}</dd></div>)}<div><dt className="text-xs text-slate-500">Website</dt><dd className="mt-1 text-sm">{business.website ? <a className="inline-flex items-center gap-1 text-[#33C5E0]" href={business.website} target="_blank" rel="noreferrer">{business.website}<ExternalLink size={12}/></a> : <span className="text-slate-400">Not provided</span>}</dd></div></dl></section>
      <section className="rounded-2xl border border-white/10 bg-white/[0.03] p-5"><h2 className="text-sm font-semibold">Registration documents</h2>{business.registration_documents.length ? <ul className="mt-3 space-y-2">{business.registration_documents.map((document,index) => <li key={`${document}-${index}`}><button onClick={() => { if (kit && address) void openBusinessDocument(kit, address, document).catch((cause) => setError(cause instanceof Error ? cause.message : "Could not open document.")); }} className="text-sm text-[#33C5E0] underline">Registration document {index + 1}</button></li>)}</ul> : <p className="mt-2 text-sm text-slate-400">No documents have been added.</p>}</section>
      <section className="rounded-2xl border border-white/10 bg-white/[0.03] p-5"><div className="flex items-center justify-between"><h2 className="text-sm font-semibold">Linked succession plans</h2><Link className="text-xs text-[#33C5E0] hover:underline" href="/asset-owner/businesses/new">Edit profile</Link></div>{plans.length ? <ul className="mt-3 space-y-2">{plans.map((plan) => <li key={plan.id}><Link className="block rounded-xl border border-white/10 p-3 hover:bg-white/5" href={`/asset-owner/plans/${encodeURIComponent(plan.id)}`}><span className="text-sm font-medium text-white">{plan.title || `${plan.token_address ?? "USDC"} succession plan`}</span><span className="mt-1 block text-xs capitalize text-slate-400">{plan.status}</span></Link></li>)}</ul> : <p className="mt-2 text-sm text-slate-400">No succession plans are linked yet. Edit the profile to add a plan.</p>}</section>
    </>}
  </main>;
}
