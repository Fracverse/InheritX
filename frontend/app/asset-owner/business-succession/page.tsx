"use client";

import { useEffect, useRef } from "react";
import Link from "next/link";
import {
  Activity,
  ArrowRight,
  Boxes,
  Building2,
  CheckCircle2,
  CircleDashed,
  Clock,
  FileText,
  PlayCircle,
  PlusCircle,
  RefreshCw,
  Users,
} from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import { useAppStore } from "@/store";
import { useWalletResource } from "@/hooks/useWalletResource";
import {
  getBusinessDashboard,
  type BusinessActivity,
  type BusinessDashboard,
  type PendingAction,
} from "@/app/lib/api/businesses";
import { BusinessLogo } from "@/components/business/BusinessLogo";
import { MetricCard } from "@/components/business/MetricCard";
import { CREATE_PLAN_HREF, PlanList, planHref } from "@/components/business/PlanList";
import {
  ConnectWalletState,
  EmptyState,
  ErrorState,
  LoadingState,
  primaryButton,
  secondaryButton,
} from "@/components/business/StateViews";
import { VerificationBadge } from "@/components/business/StatusBadges";
import { formatDate } from "@/util/date";

const REGISTER_HREF = "/asset-owner/businesses/new";
const panel = "rounded-2xl border border-white/10 bg-white/[0.03] p-5";

const ACTIVITY_LABELS: Record<string, string> = {
  business_registered: "Business registered",
  profile_updated: "Business profile updated",
  profile_submitted: "Business profile submitted for verification",
  plan_draft_saved: "Succession plan draft saved",
  plan_submitted: "Succession plan submitted",
  plan_updated: "Succession plan updated",
  plan_linked: "Inheritance plan linked",
  asset_registered: "Asset registered",
};

function activityLabel({ action, subject }: BusinessActivity): string {
  const words = action.replaceAll("_", " ");
  const label = ACTIVITY_LABELS[action] ?? words.charAt(0).toUpperCase() + words.slice(1);
  return subject ? `${label}: ${subject}` : label;
}

const ACTION_LABELS: Record<PendingAction["kind"], string> = {
  complete_profile: "Complete and submit the business profile",
  correct_profile: "Correct the rejected business profile",
  finish_plan_draft: "Finish the succession plan draft",
  plan_awaiting_review: "Succession plan is waiting for review",
  plan_triggered: "Succession has been triggered",
};

function actionHref(action: PendingAction, plans: BusinessDashboard["plans"]): string {
  const plan = plans.find(
    (item) => item.id === action.plan_id && item.business_id === action.business_id,
  );
  return plan
    ? planHref(plan)
    : `${REGISTER_HREF}?id=${encodeURIComponent(action.business_id)}`;
}

function Dashboard({ dashboard }: { dashboard: BusinessDashboard }) {
  const { metrics, businesses, plans, pending_actions, recent_activity } = dashboard;
  // Only an owner can store a plan for a business.
  const canCreatePlan = businesses.some((business) => business.your_role === "owner");

  return (
    <>
      <section aria-label="Metrics" className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <MetricCard label="Registered businesses" value={metrics.businesses} icon={Building2} />
        <MetricCard
          label="Succession plans"
          value={metrics.plans.total}
          detail={metrics.plans.cancelled ? `${metrics.plans.cancelled} cancelled` : undefined}
          icon={FileText}
        />
        <MetricCard label="Designated successors" value={metrics.successors} icon={Users} />
        <MetricCard
          label="Registered assets"
          value={metrics.assets}
          detail={`${metrics.selected_assets} included in a plan`}
          icon={Boxes}
        />
        <MetricCard label="Draft plans" value={metrics.plans.draft} icon={CircleDashed} />
        <MetricCard label="Pending plans" value={metrics.plans.pending} icon={Clock} />
        <MetricCard label="Active plans" value={metrics.plans.active} icon={PlayCircle} />
        <MetricCard label="Completed plans" value={metrics.plans.completed} icon={CheckCircle2} />
      </section>

      {pending_actions.length > 0 && (
        <section aria-labelledby="actions-heading" className={panel}>
          <h2 id="actions-heading" className="mb-3 text-sm font-semibold">
            Pending actions
          </h2>
          <ul className="space-y-2">
            {pending_actions.map((action) => (
              <li key={`${action.kind}:${action.business_id}:${action.plan_id}`}>
                <Link
                  href={actionHref(action, plans)}
                  className="flex items-center gap-3 rounded-xl border border-yellow-500/20 bg-yellow-500/5 p-3 text-sm hover:bg-yellow-500/10"
                >
                  <span className="min-w-0 flex-1">
                    {ACTION_LABELS[action.kind]}
                    <span className="block truncate text-xs text-slate-400">
                      {action.business_name}
                    </span>
                  </span>
                  <ArrowRight size={14} aria-hidden="true" className="shrink-0 text-slate-400" />
                </Link>
              </li>
            ))}
          </ul>
        </section>
      )}

      <div className="grid items-start gap-6 lg:grid-cols-2">
        <section aria-labelledby="businesses-heading" className={panel}>
          <h2 id="businesses-heading" className="mb-3 text-sm font-semibold">
            Businesses
          </h2>
          <ul className="space-y-2">
            {businesses.map((business) => (
              <li key={business.id}>
                <Link
                  href={`/asset-owner/businesses/${encodeURIComponent(business.id)}`}
                  className="flex items-center gap-3 rounded-xl border border-white/[0.08] p-3 hover:bg-white/5"
                >
                  <BusinessLogo business={business} />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-sm font-medium">{business.name}</span>
                    <span className="block truncate text-xs text-slate-400">
                      {[
                        business.industry,
                        `${business.asset_count} asset${business.asset_count === 1 ? "" : "s"}`,
                        business.your_role,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </span>
                  </span>
                  <VerificationBadge status={business.status} />
                </Link>
              </li>
            ))}
          </ul>
        </section>

        <section aria-labelledby="plans-heading" className={panel}>
          <h2 id="plans-heading" className="mb-3 text-sm font-semibold">
            Succession plans
          </h2>
          {plans.length > 0 ? (
            <PlanList plans={plans} showBusiness />
          ) : (
            <EmptyState
              icon={FileText}
              title="No succession plans yet"
              description="A plan sets who takes over a business, which assets they receive and when."
            >
              {canCreatePlan && (
                <Link href={CREATE_PLAN_HREF} className={primaryButton}>
                  Create a plan
                </Link>
              )}
            </EmptyState>
          )}
        </section>
      </div>

      <section aria-labelledby="activity-heading" className={panel}>
        <h2 id="activity-heading" className="mb-3 flex items-center gap-2 text-sm font-semibold">
          <Activity size={15} aria-hidden="true" /> Recent activity
        </h2>
        <ul className="divide-y divide-white/5">
          {recent_activity.map((event, index) => (
            <li key={index} className="flex items-center justify-between gap-3 py-2.5 text-sm">
              <span className="min-w-0">
                <span className="block truncate">{activityLabel(event)}</span>
                <span className="block truncate text-xs text-slate-400">{event.business_name}</span>
              </span>
              <time dateTime={event.occurred_at} className="shrink-0 text-xs text-slate-500">
                {formatDate(event.occurred_at)}
              </time>
            </li>
          ))}
        </ul>
      </section>
    </>
  );
}

export default function BusinessSuccessionPage() {
  const { address } = useWallet();
  const { isConnected, data, error, loading, refreshing, reload } = useWalletResource(
    "business-dashboard",
    getBusinessDashboard,
  );

  // Status changes of linked plans arrive over the WebSocket.
  const connectWs = useAppStore((state) => state.connectWs);
  const disconnectWs = useAppStore((state) => state.disconnectWs);
  const planEvent = useAppStore((state) => state.lastPlanEvent);
  useEffect(() => {
    if (!address) return;
    connectWs(address);
    return () => disconnectWs();
  }, [address, connectWs, disconnectWs]);

  const handledEvent = useRef(planEvent);
  useEffect(() => {
    if (!planEvent || handledEvent.current === planEvent) return;
    handledEvent.current = planEvent;
    if (data?.plans.some((plan) => plan.id === planEvent.plan_id)) void reload();
  }, [planEvent, data, reload]);

  const hasBusinesses = Boolean(data?.businesses.length);

  return (
    <div className="max-w-6xl space-y-6 text-white">
      <header className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold">Business Succession</h1>
          <p className="mt-1 text-sm text-slate-400">
            Your businesses, their succession plans, successors and assets.
          </p>
        </div>
        {hasBusinesses && (
          <div className="flex flex-wrap gap-3">
            <button
              type="button"
              disabled={refreshing}
              onClick={() => void reload()}
              className={secondaryButton}
            >
              <RefreshCw size={14} aria-hidden="true" className={refreshing ? "animate-spin" : ""} />
              Refresh
            </button>
            <Link href={REGISTER_HREF} className={secondaryButton}>
              <Building2 size={14} aria-hidden="true" /> Register business
            </Link>
            <Link href={CREATE_PLAN_HREF} className={primaryButton}>
              <PlusCircle size={14} aria-hidden="true" /> Create plan
            </Link>
          </div>
        )}
      </header>

      {!isConnected ? (
        <ConnectWalletState description="Your wallet identifies the businesses you can access." />
      ) : loading ? (
        <LoadingState label="Loading dashboard" rows={4} />
      ) : (
        <>
          {error && <ErrorState message={error} onRetry={() => void reload()} />}
          {data &&
            (hasBusinesses ? (
              <Dashboard dashboard={data} />
            ) : (
              <EmptyState
                icon={Building2}
                title="Register your first business"
                description="Add a business profile first. You can then register its assets, name successors and create a succession plan."
              >
                <Link href={REGISTER_HREF} className={primaryButton}>
                  Register a business
                </Link>
              </EmptyState>
            ))}
        </>
      )}
    </div>
  );
}
