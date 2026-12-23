"use client";

import Link from "next/link";
import { useParams } from "next/navigation";
import { ArrowLeft } from "lucide-react";
import { useWalletResource } from "@/hooks/useWalletResource";
import { getBusiness, type BusinessPlan } from "@/app/lib/api/businesses";
import { planTitle } from "@/components/business/PlanList";
import { ConnectWalletState, ErrorState, LoadingState } from "@/components/business/StateViews";
import { PlanStageBadge } from "@/components/business/StatusBadges";
import { formatDate } from "@/util/date";

const panel = "rounded-2xl border border-white/10 bg-white/[0.03] p-5";

const readable = (value: string) => {
  const text = value.replaceAll("_", " ");
  return text.charAt(0).toUpperCase() + text.slice(1);
};

function PlanDetails({ plan }: { plan: BusinessPlan }) {
  const facts = [
    ["Business", plan.business_name],
    ["Condition", plan.condition ? readable(plan.condition) : "Not provided"],
    ["Guardians", plan.guardian_count ?? "Not provided"],
    ["Assets included", plan.asset_ids.length],
    ["Created", formatDate(plan.created_at)],
    ["Updated", formatDate(plan.updated_at)],
  ] as const;

  return (
    <>
      <header className={`${panel} flex flex-wrap items-center justify-between gap-3`}>
        <h1 className="text-2xl font-semibold">{planTitle(plan)}</h1>
        <PlanStageBadge stage={plan.stage} />
      </header>
      <section aria-label="Plan details" className={panel}>
        <dl className="grid gap-4 sm:grid-cols-2">
          {facts.map(([label, value]) => (
            <div key={label}>
              <dt className="text-xs text-slate-500">{label}</dt>
              <dd className="mt-1 text-sm text-slate-200">{value}</dd>
            </div>
          ))}
        </dl>
      </section>
      <section aria-labelledby="successors-heading" className={panel}>
        <h2 id="successors-heading" className="text-sm font-semibold">
          Successors
        </h2>
        {plan.successors.length === 0 ? (
          <p className="mt-2 text-sm text-slate-400">No successors have been added.</p>
        ) : (
          <ul className="mt-3 space-y-2">
            {plan.successors.map((successor, index) => (
              <li
                key={index}
                className="flex items-center justify-between gap-3 rounded-xl border border-white/[0.08] p-3"
              >
                <span className="min-w-0">
                  <span className="block truncate text-sm">
                    {successor.name || successor.email || successor.wallet_address}
                  </span>
                  <span className="block truncate text-xs text-slate-400">
                    {[successor.relationship, successor.email].filter(Boolean).join(" · ")}
                  </span>
                </span>
                {successor.allocation_percent !== null && (
                  <span className="text-sm">{successor.allocation_percent}%</span>
                )}
              </li>
            ))}
          </ul>
        )}
      </section>
    </>
  );
}

export default function BusinessPlanPage() {
  const { businessId, planId } = useParams<{ businessId: string; planId: string }>();
  const { isConnected, data, error, loading, reload } = useWalletResource(
    `business:${businessId}`,
    (signer) => getBusiness(signer, businessId),
  );
  const plan = data?.plans.find((item) => item.id === planId);

  return (
    <div className="mx-auto max-w-3xl space-y-6 text-white">
      <Link
        href={`/asset-owner/businesses/${encodeURIComponent(businessId)}`}
        className="inline-flex items-center gap-2 text-sm text-slate-400 hover:text-white"
      >
        <ArrowLeft size={16} aria-hidden="true" /> Business profile
      </Link>
      {!isConnected ? (
        <ConnectWalletState description="Only members of a business can view its plans." />
      ) : loading ? (
        <LoadingState label="Loading plan" />
      ) : (
        <>
          {error && <ErrorState message={error} onRetry={() => void reload()} />}
          {plan && <PlanDetails plan={plan} />}
          {data && !plan && <ErrorState message="This plan is not part of the business." />}
        </>
      )}
    </div>
  );
}
