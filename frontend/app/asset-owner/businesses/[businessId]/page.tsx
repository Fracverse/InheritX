"use client";

import { useState } from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { ArrowLeft, ExternalLink, FileText, Pencil, PlusCircle } from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import { useWalletResource } from "@/hooks/useWalletResource";
import {
  getBusiness,
  openBusinessDocument,
  type BusinessDocument,
  type BusinessProfile,
} from "@/app/lib/api/businesses";
import { countryName } from "@/app/lib/countries";
import { BusinessLogo } from "@/components/business/BusinessLogo";
import { CREATE_PLAN_HREF, PlanList } from "@/components/business/PlanList";
import {
  ConnectWalletState,
  EmptyState,
  ErrorState,
  LoadingState,
  primaryButton,
  secondaryButton,
} from "@/components/business/StateViews";
import { VerificationStatus } from "@/components/business/StatusBadges";
import { formatDate } from "@/util/date";

const panel = "rounded-2xl border border-white/10 bg-white/[0.03] p-5";

function Detail({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs text-slate-500">{label}</dt>
      <dd className="mt-1 break-words text-sm text-slate-200">
        {children || <span className="text-slate-500">Not provided</span>}
      </dd>
    </div>
  );
}

function Documents({ documents }: { documents: BusinessDocument[] }) {
  const { address, signMessage } = useWallet();
  const [opening, setOpening] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const open = async (id: string) => {
    if (!address) return;
    setOpening(id);
    setError(null);
    try {
      await openBusinessDocument({ address, signMessage }, id);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not open this document.");
    } finally {
      setOpening(null);
    }
  };

  return <main className="mx-auto max-w-4xl space-y-6 px-4 py-8 text-white">
    <Link href="/asset-owner" className="inline-flex items-center gap-2 text-sm text-slate-400 hover:text-white"><ArrowLeft size={16}/> Dashboard</Link>
    {!isConnected ? <p className="rounded-xl border border-white/10 p-5 text-sm text-slate-300">Connect the wallet that owns this business to view its details.</p> : loading ? <div className="flex items-center gap-2 py-16 text-sm text-slate-400"><Loader2 className="animate-spin" size={18}/>Loading business profile…</div> : error ? <p role="alert" className="rounded-xl border border-red-500/20 bg-red-500/5 p-5 text-sm text-red-200">{error}</p> : business && <>
      <header className="rounded-2xl border border-[#33C5E0]/20 bg-gradient-to-br from-[#33C5E0]/10 to-white/[0.02] p-6">
        <div className="flex flex-wrap items-start justify-between gap-4"><div className="flex items-center gap-4"><span className="flex h-14 w-14 items-center justify-center rounded-xl bg-[#33C5E0]/10 text-[#33C5E0]"><Building2/></span><div><p className="text-xs font-semibold uppercase tracking-wider text-[#33C5E0]">Business profile</p><h1 className="mt-1 text-2xl font-semibold">{business.name}</h1><p className="mt-1 text-sm text-slate-400">Created {new Date(business.created_at).toLocaleDateString()}</p></div></div><div className="flex items-center gap-3"><span className="rounded-full border border-white/10 bg-white/5 px-3 py-1 text-xs capitalize text-slate-200">{business.status}</span><Link href={`/asset-owner/businesses/new?id=${encodeURIComponent(business.id)}`} className="rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-200 hover:bg-white/5">Edit profile</Link><Link href={`/asset-owner/businesses/${encodeURIComponent(business.id)}/verification`} className="rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-200 hover:bg-white/5">Ownership verification</Link></div></div>
        <p className="mt-5 max-w-3xl text-sm leading-6 text-slate-300">{business.description || "No business description provided."}</p>
      </header>

      <VerificationStatus status={business.status} />

      <section aria-labelledby="registration-heading" className={panel}>
        <h2 id="registration-heading" className="text-sm font-semibold">
          Registration details
        </h2>
        <dl className="mt-4 grid gap-4 sm:grid-cols-2">
          <Detail label="Industry">{business.industry}</Detail>
          <Detail label="Registration number">{business.registration_number}</Detail>
          <Detail label="Country of registration">{countryName(business.country)}</Detail>
          <Detail label="Address">{business.address}</Detail>
          <Detail label="Website">
            {/^https?:\/\//i.test(business.website) && (
              <a
                className="inline-flex max-w-full items-center gap-1 text-[#33C5E0] hover:underline"
                href={business.website}
                target="_blank"
                rel="noopener noreferrer"
              >
                <span className="truncate">{business.website}</span>
                <ExternalLink size={12} aria-hidden="true" className="shrink-0" />
              </a>
            )}
          </Detail>
          <Detail label="Owner">{business.owner_name}</Detail>
        </dl>
      </section>

      <Documents documents={business.documents} />

      <section aria-labelledby="plans-heading" className={panel}>
        <h2 id="plans-heading" className="mb-3 text-sm font-semibold">
          Linked succession plans
        </h2>
        {business.plans.length > 0 ? (
          <PlanList plans={business.plans} />
        ) : (
          <EmptyState
            icon={FileText}
            title="No succession plans yet"
            description={
              canCreatePlan
                ? "Create a plan to decide who takes over this business and when."
                : "Plans the owner creates for this business will appear here."
            }
          />
        )}
      </section>
    </>
  );
}

export default function BusinessDetailsPage() {
  const { businessId } = useParams<{ businessId: string }>();
  const { isConnected, data, error, loading, reload } = useWalletResource(
    `business:${businessId}`,
    (signer) => getBusiness(signer, businessId),
  );

  return (
    <div className="mx-auto max-w-4xl space-y-6 text-white">
      <Link
        href="/asset-owner/business-succession"
        className="inline-flex items-center gap-2 text-sm text-slate-400 hover:text-white"
      >
        <ArrowLeft size={16} aria-hidden="true" /> Business Succession
      </Link>
      {!isConnected ? (
        <ConnectWalletState description="Only members of a business can view its profile." />
      ) : loading ? (
        <LoadingState label="Loading business profile" />
      ) : (
        <>
          {error && <ErrorState message={error} onRetry={() => void reload()} />}
          {data && <Profile business={data} />}
        </>
      )}
    </div>
  );
}
