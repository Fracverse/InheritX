import Link from "next/link";
import { ChevronRight } from "lucide-react";
import type { BusinessPlan } from "@/app/lib/api/businesses";
import { formatDate } from "@/util/date";
import { PlanStageBadge } from "./StatusBadges";

export const CREATE_PLAN_HREF = "/asset-owner/business-plans/new";

export function planTitle(plan: BusinessPlan): string {
  return plan.kind === "inheritance" ? "Inheritance plan" : "Succession plan";
}

export function planHref(plan: BusinessPlan): string {
  // The wizard restores the saved draft once its business is chosen.
  if (plan.stage === "draft") return CREATE_PLAN_HREF;
  if (plan.kind === "inheritance") return `/asset-owner/plans/${encodeURIComponent(plan.id)}`;
  return `/asset-owner/businesses/${encodeURIComponent(plan.business_id)}/plans/${encodeURIComponent(plan.id)}`;
}

export function PlanList({ plans, showBusiness }: { plans: BusinessPlan[]; showBusiness?: boolean }) {
  return (
    <ul className="space-y-2">
      {plans.map((plan) => (
        <li key={`${plan.business_id}:${plan.id}`}>
          <Link
            href={planHref(plan)}
            className="flex items-center gap-3 rounded-xl border border-white/[0.08] p-3 hover:bg-white/5"
          >
            <span className="min-w-0 flex-1">
              <span className="block truncate text-sm font-medium text-white">
                {showBusiness ? `${plan.business_name} · ${planTitle(plan)}` : planTitle(plan)}
              </span>
              <span className="text-xs text-slate-400">
                {plan.successors.length} successor{plan.successors.length === 1 ? "" : "s"} · updated{" "}
                {formatDate(plan.updated_at)}
              </span>
            </span>
            <PlanStageBadge stage={plan.stage} />
            <ChevronRight size={14} aria-hidden="true" className="shrink-0 text-slate-500" />
          </Link>
        </li>
      ))}
    </ul>
  );
}
