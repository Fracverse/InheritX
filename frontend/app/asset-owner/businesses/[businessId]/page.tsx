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

  return (
    <section aria-labelledby="documents-heading" className={panel}>
      <h2 id="documents-heading" className="text-sm font-semibold">
        Registration documents
      </h2>
      {error && (
        <div className="mt-3">
          <ErrorState message={error} />
        </div>
      )}
      {documents.length === 0 ? (
        <p className="mt-2 text-sm text-slate-400">No documents have been added.</p>
      ) : (
        <ul className="mt-3 space-y-2">
          {documents.map((document) => (
            <li
              key={document.id}
              className="flex items-center gap-3 rounded-xl border border-white/[0.08] p-3"
            >
              <FileText size={16} aria-hidden="true" className="shrink-0 text-slate-400" />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-sm">{document.filename}</span>
                <span className="text-xs text-slate-500">
                  Uploaded {formatDate(document.uploaded_at)}
                </span>
              </span>
              <button
                type="button"
                aria-label={`Open ${document.filename}`}
                disabled={opening !== null}
                onClick={() => void open(document.id)}
                className="text-xs text-[#33C5E0] hover:underline disabled:opacity-50"
              >
                {opening === document.id ? "Opening" : "Open"}
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function Profile({ business }: { business: BusinessProfile }) {
  // Only the owner can store a succession plan for the business.
  const canCreatePlan = business.your_role === "owner";
  const editHref = `/asset-owner/businesses/new?id=${encodeURIComponent(business.id)}`;

  return (
    <>
      <header className={panel}>
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div className="flex min-w-0 items-center gap-4">
            <BusinessLogo business={business} />
            <div className="min-w-0">
              <h1 className="break-words text-2xl font-semibold">{business.name}</h1>
              <p className="mt-1 text-xs text-slate-400">
                Created {formatDate(business.created_at)} · Updated {formatDate(business.updated_at)}
              </p>
            </div>
          </div>
          <div className="flex flex-wrap gap-3">
            {business.can_edit && (
              <Link href={editHref} className={secondaryButton}>
                <Pencil size={14} aria-hidden="true" /> Edit profile
              </Link>
            )}
            {canCreatePlan && (
              <Link href={CREATE_PLAN_HREF} className={primaryButton}>
                <PlusCircle size={14} aria-hidden="true" /> Create plan
              </Link>
            )}
          </div>
        </div>
        <p className="mt-5 max-w-3xl whitespace-pre-line text-sm leading-6 text-slate-300">
          {business.description || "No business description provided."}
        </p>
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
