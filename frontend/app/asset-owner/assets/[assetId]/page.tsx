"use client";

import { useEffect, useRef, useState } from "react";
import { useParams, useRouter } from "next/navigation";
import Link from "next/link";
import { categoryLabel, trimDecimal } from "@/app/lib/businessAssetDisplay";
import {
  AlertCircle,
  ArrowLeft,
  Building2,
  Download,
  FileText,
  Link2,
  Lock,
  Scale,
  Trash2,
} from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import { ApiError } from "@/app/lib/api/client";
import {
  businessAssetsAPI,
  type AssetVerificationStatus,
  type BusinessAsset,
  type BusinessAssetDocument,
} from "@/app/lib/api/businessAssets";

const BADGE = "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs font-semibold border";
const NEUTRAL = "bg-slate-500/10 text-slate-300 border-slate-500/20";
const CARD = "rounded-2xl bg-white/[0.03] border border-white/[0.08] p-5";

const VERIFICATION: Record<AssetVerificationStatus, { label: string; className: string }> = {
  verified: { label: "Documents verified", className: "bg-emerald-500/10 text-emerald-400 border-emerald-500/20" },
  pending: { label: "Verification pending", className: "bg-yellow-500/10 text-yellow-400 border-yellow-500/20" },
  rejected: { label: "Verification rejected", className: "bg-red-500/10 text-red-400 border-red-500/20" },
  unverified: { label: "Not verified", className: NEUTRAL },
};

const PLAN_STATUS: Record<string, string> = {
  ACTIVE: "bg-emerald-500/10 text-emerald-400 border-emerald-500/20",
  TRIGGERING: "bg-orange-500/10 text-orange-400 border-orange-500/20",
  TRIGGERED: "bg-orange-500/10 text-orange-400 border-orange-500/20",
  CLAIMABLE: "bg-orange-500/10 text-orange-400 border-orange-500/20",
  PAID_OUT: "bg-blue-500/10 text-blue-400 border-blue-500/20",
};

const formatDate = (value: string) =>
  new Date(value).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });

/** Groups thousands without converting to a float, which would round large values. */
function formatValue(value: string, currency: string | null) {
  const [whole, fraction] = value.split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return [fraction ? `${grouped}.${fraction}` : grouped, currency].filter(Boolean).join(" ");
}

function formatSize(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** Wallet kits reject with plain `{ message }` objects rather than Errors. */
function errorMessage(error: unknown, fallback: string) {
  if (error instanceof ApiError) {
    if (error.statusCode === 401) return "Your identity could not be confirmed. Please sign in with your wallet again.";
    if (error.statusCode === 403) return "You are not authorized to view or manage this asset.";
    if (error.statusCode === 404) return "Not found. It may have been removed, or your wallet does not have access to it.";
  }
  const message = (error as { message?: unknown } | null)?.message;
  return typeof message === "string" && message ? message : fallback;
}

function InfoRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex items-start justify-between py-3 border-b border-white/5 last:border-0 gap-4">
      <dt className="text-xs text-slate-400 shrink-0 pt-0.5">{label}</dt>
      <dd className="text-sm text-right text-slate-200 font-medium min-w-0 break-all">{children}</dd>
    </div>
  );
}

function LedgerBadge({ onChain }: { onChain: boolean }) {
  return onChain ? (
    <span className={`${BADGE} bg-[#33C5E0]/10 text-[#33C5E0] border-[#33C5E0]/20`}>
      <Link2 size={12} aria-hidden /> On-chain asset
    </span>
  ) : (
    <span className={`${BADGE} bg-amber-500/10 text-amber-300 border-amber-500/20`}>
      <Building2 size={12} aria-hidden /> Off-chain asset
    </span>
  );
}

export default function BusinessAssetPage() {
  const { assetId } = useParams<{ assetId: string }>();
  const { address } = useWallet();
  // Remounting per asset and wallet guarantees that details loaded for one
  // account are never left on screen after switching to another.
  return <AssetDetails key={`${assetId}:${address ?? ""}`} assetId={assetId} />;
}

function AssetDetails({ assetId }: { assetId: string }) {
  const router = useRouter();
  const { address, signMessage, openModal } = useWallet();
  const [asset, setAsset] = useState<BusinessAsset | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [confirmingRemoval, setConfirmingRemoval] = useState(false);
  const signer = address ? { address, signMessage } : null;

  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const load = async () => {
    if (!signer) return;
    setLoading(true);
    setError(null);
    try {
      const next = await businessAssetsAPI.getAsset(assetId, signer);
      if (mounted.current) setAsset(next);
    } catch (err) {
      if (mounted.current) setError(errorMessage(err, "Failed to load asset."));
    } finally {
      if (mounted.current) setLoading(false);
    }
  };

  const download = async (doc: BusinessAssetDocument) => {
    if (!signer) return;
    setBusy(doc.id);
    setActionError(null);
    try {
      const url = URL.createObjectURL(await businessAssetsAPI.downloadDocument(assetId, doc.id, signer));
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = doc.filename;
      anchor.click();
      URL.revokeObjectURL(url);
    } catch (err) {
      if (mounted.current) setActionError(errorMessage(err, "Download failed."));
    } finally {
      if (mounted.current) setBusy(null);
    }
  };

  const remove = async () => {
    if (!signer) return;
    setBusy("remove");
    setActionError(null);
    try {
      await businessAssetsAPI.removeAsset(assetId, signer);
      if (mounted.current) router.push("/asset-owner");
    } catch (err) {
      if (!mounted.current) return;
      setActionError(errorMessage(err, "Failed to remove asset."));
      setBusy(null);
      setConfirmingRemoval(false);
    }
  };

  if (loading) {
    return (
      <div role="status" aria-label="Loading asset" className="space-y-4 max-w-3xl">
        <div className="h-8 w-40 rounded-xl bg-white/5 animate-pulse" />
        <div className="h-48 rounded-2xl bg-white/5 animate-pulse" />
        <div className="h-64 rounded-2xl bg-white/5 animate-pulse" />
      </div>
    );
  }

  if (!asset) {
    return (
      <div className="flex flex-col items-center gap-4 py-20 text-center">
        {error ? <AlertCircle size={32} className="text-red-400" aria-hidden /> : <Lock size={32} className="text-[#33C5E0]" aria-hidden />}
        <h1 className="text-lg font-semibold text-white">Asset details</h1>
        <p role={error ? "alert" : undefined} className="text-sm text-slate-300 max-w-sm">
          {error ??
            (address
              ? "Asset details are only available to authorized users. Sign a message with your wallet to continue; it costs nothing."
              : "Connect a wallet with access to this business to view its assets.")}
        </p>
        <button
          onClick={signer ? load : openModal}
          className="px-4 py-2 rounded-xl text-sm font-medium bg-[#33C5E0]/10 text-[#33C5E0] border border-[#33C5E0]/20 hover:bg-[#33C5E0]/20 transition-colors"
        >
          {error ? "Try again" : address ? "Sign to view asset" : "Connect wallet"}
        </button>
      </div>
    );
  }

  const onChain = asset.ledger_type === "on_chain";
  const verification = VERIFICATION[asset.verification_status] ?? VERIFICATION.unverified;

  return (
    <div className="animate-fade-in space-y-5 max-w-3xl">
      <div className="flex items-start gap-3">
        <button
          onClick={() => router.back()}
          className="p-2 rounded-xl border border-white/10 text-slate-400 hover:text-white hover:bg-white/5 transition-colors"
          aria-label="Go back"
        >
          <ArrowLeft size={15} />
        </button>
        <div className="min-w-0">
          <h1 className="text-xl font-semibold text-white break-words">{asset.name}</h1>
          <p className="text-xs text-slate-400 mt-0.5">{categoryLabel(asset.category)}</p>
          <div className="flex flex-wrap gap-2 mt-2">
            <LedgerBadge onChain={onChain} />
            <span className={`${BADGE} ${verification.className}`}>{verification.label}</span>
          </div>
        </div>
      </div>

      <aside className="flex gap-3 rounded-2xl border border-amber-500/20 bg-amber-500/5 p-4" aria-label="Legal ownership notice">
        <Scale size={16} className="text-amber-300 shrink-0 mt-0.5" aria-hidden />
        <p className="text-xs text-slate-300 leading-relaxed">
          Registering an asset in InheritX does not establish, transfer or prove legal ownership.
          Ownership details are declared by the registrant, and verification covers only the documents
          supplied. Legal title depends on the law and official records that apply to the asset.
        </p>
      </aside>

      {actionError && (
        <p role="alert" className="rounded-xl border border-red-500/20 bg-red-500/10 px-4 py-3 text-sm text-red-300">
          {actionError}
        </p>
      )}

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-2">Overview</h2>
        <p className="text-sm text-slate-300 whitespace-pre-wrap break-words mb-2">
          {asset.description || "No description provided."}
        </p>
        <dl>
          <InfoRow label="Estimated value">
            {asset.estimated_value === null ? "Not provided" : formatValue(asset.estimated_value, asset.currency)}
          </InfoRow>
          {asset.valued_at && <InfoRow label="Valued on">{formatDate(asset.valued_at)}</InfoRow>}
          {asset.verified_at && asset.verification_status === "verified" && (
            <InfoRow label="Documents verified on">{formatDate(asset.verified_at)}</InfoRow>
          )}
        </dl>
      </section>

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-2">Ownership information</h2>
        <dl>
          <InfoRow label="Registered under">{asset.business_name}</InfoRow>
          <InfoRow label="Registered by"><span className="font-mono text-[#33C5E0]">{asset.registered_by}</span></InfoRow>
          <InfoRow label="Declared legal owner">{asset.declared_legal_owner || "Not declared"}</InfoRow>
          <InfoRow label="Declared share">
            {asset.ownership_share_bps === null ? "Not declared" : `${asset.ownership_share_bps / 100}%`}
          </InfoRow>
          {asset.quantity && <InfoRow label="Quantity">{trimDecimal(asset.quantity)}</InfoRow>}
          {asset.identifier && <InfoRow label="Identification">{asset.identifier}</InfoRow>}
        </dl>
      </section>

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-2">{onChain ? "On-chain record" : "Off-chain record"}</h2>
        {onChain ? (
          <dl>
            <InfoRow label="Network">{asset.network}</InfoRow>
            <InfoRow label="Contract address"><span className="font-mono text-[#33C5E0]">{asset.contract_address}</span></InfoRow>
          </dl>
        ) : (
          <p className="text-sm text-slate-300">
            This asset exists outside the blockchain. InheritX holds a record of it but cannot move it;
            any transfer must be completed through the applicable legal process.
          </p>
        )}
      </section>

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-3">Transfer restrictions</h2>
        {asset.transfer_restrictions.length === 0 ? (
          <p className="text-sm text-slate-400">No restrictions recorded. Others may still apply by law or contract.</p>
        ) : (
          <ul className="space-y-2">
            {asset.transfer_restrictions.map((restriction, index) => (
              <li key={index} className="flex gap-2 text-sm text-slate-200">
                <Lock size={13} className="text-orange-400 shrink-0 mt-1" aria-hidden /> {restriction}
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-3">Supporting documents ({asset.documents.length})</h2>
        {asset.documents.length === 0 ? (
          <p className="text-sm text-slate-400">No supporting documents uploaded.</p>
        ) : (
          <ul className="space-y-2">
            {asset.documents.map((doc) => (
              <li key={doc.id} className="flex items-center gap-3 p-3 rounded-xl bg-white/[0.03] border border-white/5">
                <FileText size={16} className="text-[#33C5E0] shrink-0" aria-hidden />
                <div className="flex-1 min-w-0">
                  <p className="text-sm text-slate-200 truncate">{doc.filename}</p>
                  <p className="text-xs text-slate-400">
                    {doc.document_type} · {formatSize(doc.size_bytes)} · {formatDate(doc.uploaded_at)}
                  </p>
                </div>
                <button
                  onClick={() => download(doc)}
                  disabled={busy !== null}
                  aria-label={`Download ${doc.filename}`}
                  className="p-2 rounded-lg text-slate-300 hover:text-white hover:bg-white/5 disabled:opacity-50"
                >
                  <Download size={15} />
                </button>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-3">Associated succession plans ({asset.plans.length})</h2>
        {asset.plans.length === 0 ? (
          <p className="text-sm text-slate-400">This asset is not assigned to a succession plan.</p>
        ) : (
          <ul className="space-y-2">
            {asset.plans.map((plan) => {
              const isSuccession = plan.kind === "business_succession";
              const row = "flex items-center gap-3 p-3 rounded-xl bg-white/[0.03] border border-white/5";
              const summary = (
                <>
                  <span className="flex-1 min-w-0">
                    <span className="block text-sm text-slate-200 truncate">
                      {isSuccession ? "Business succession plan" : `${plan.token_address} Plan`}
                    </span>
                    <span className="block text-xs text-slate-400 font-mono truncate">{plan.id}</span>
                    <span className="block text-xs text-slate-400">Assigned {formatDate(plan.assigned_at)}</span>
                  </span>
                  <span className={`${BADGE} ${PLAN_STATUS[plan.status] ?? NEUTRAL}`}>{plan.status.replace(/_/g, " ")}</span>
                </>
              );
              return (
                <li key={plan.id}>
                  {/* Business succession plans have no page under /plans. */}
                  {isSuccession ? (
                    <div className={row}>{summary}</div>
                  ) : (
                    <Link href={`/asset-owner/plans/${encodeURIComponent(plan.id)}`} className={`${row} hover:bg-white/5`}>
                      {summary}
                    </Link>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section className={CARD}>
        <h2 className="text-sm font-semibold text-white mb-2">Remove asset</h2>
        <p id="remove-help" className="text-sm text-slate-400 mb-3">
          {asset.can_remove
            ? "Removes this record from InheritX. It does not affect the underlying asset or who legally owns it."
            : asset.plans.some((plan) => plan.blocks_removal)
              ? "This asset is assigned to a succession plan that is still in progress. It can be removed once that plan is completed or cancelled."
              : "Your role in this business does not allow removing assets."}
        </p>
        <div className="flex gap-2">
          <button
            onClick={confirmingRemoval ? remove : () => setConfirmingRemoval(true)}
            disabled={!asset.can_remove || busy !== null}
            aria-describedby="remove-help"
            className="flex items-center gap-1.5 px-3 py-2 rounded-xl text-xs font-medium bg-red-500/10 text-red-400 border border-red-500/20 hover:bg-red-500/20 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <Trash2 size={12} aria-hidden />
            {busy === "remove" ? "Removing…" : confirmingRemoval ? "Confirm removal" : "Remove asset"}
          </button>
          {confirmingRemoval && busy !== "remove" && (
            <button onClick={() => setConfirmingRemoval(false)} className="px-3 py-2 text-xs text-slate-300 hover:text-white">
              Cancel
            </button>
          )}
        </div>
      </section>
    </div>
  );
}
