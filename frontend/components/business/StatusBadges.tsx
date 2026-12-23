import { BadgeCheck, CircleDashed, Clock, XCircle, type LucideIcon } from "lucide-react";
import type { PlanStage } from "@/app/lib/api/businesses";

interface Verification {
  label: string;
  description: string;
  icon: LucideIcon;
  className: string;
}

const VERIFICATION: Record<string, Verification> = {
  draft: {
    label: "Draft",
    description: "This profile has not been submitted for verification yet.",
    icon: CircleDashed,
    className: "border-slate-500/30 bg-slate-500/10 text-slate-300",
  },
  pending: {
    label: "Pending verification",
    description: "The profile was submitted and is waiting to be verified.",
    icon: Clock,
    className: "border-yellow-500/30 bg-yellow-500/10 text-yellow-300",
  },
  verified: {
    label: "Verified",
    description: "The registration details of this business have been verified.",
    icon: BadgeCheck,
    className: "border-emerald-500/30 bg-emerald-500/10 text-emerald-300",
  },
  rejected: {
    label: "Verification rejected",
    description: "Correct the profile and submit it again to be verified.",
    icon: XCircle,
    className: "border-red-500/30 bg-red-500/10 text-red-300",
  },
};

function verificationOf(status: string): Verification {
  return VERIFICATION[status] ?? { ...VERIFICATION.draft, label: status, description: "" };
}

export function VerificationBadge({ status }: { status: string }) {
  const { label, icon: Icon, className } = verificationOf(status);
  return (
    <span
      className={`inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium ${className}`}
    >
      <Icon size={13} aria-hidden="true" />
      {label}
    </span>
  );
}

export function VerificationStatus({ status }: { status: string }) {
  const { label, description, icon: Icon, className } = verificationOf(status);
  return (
    <section
      aria-label="Verification status"
      className={`flex items-start gap-3 rounded-2xl border p-4 ${className}`}
    >
      <Icon size={18} aria-hidden="true" className="mt-0.5 shrink-0" />
      <div>
        <p className="text-sm font-semibold">{label}</p>
        {description && <p className="mt-0.5 text-xs opacity-80">{description}</p>}
      </div>
    </section>
  );
}

const STAGES: Record<PlanStage, { label: string; className: string }> = {
  draft: { label: "Draft", className: "border-slate-500/30 bg-slate-500/10 text-slate-300" },
  pending: { label: "Pending", className: "border-yellow-500/30 bg-yellow-500/10 text-yellow-300" },
  active: { label: "Active", className: "border-emerald-500/30 bg-emerald-500/10 text-emerald-300" },
  completed: { label: "Completed", className: "border-blue-500/30 bg-blue-500/10 text-blue-300" },
  cancelled: { label: "Cancelled", className: "border-red-500/30 bg-red-500/10 text-red-300" },
};

export function PlanStageBadge({ stage }: { stage: PlanStage }) {
  const { label, className } = STAGES[stage];
  return (
    <span className={`shrink-0 rounded-full border px-2 py-0.5 text-[11px] font-medium ${className}`}>
      {label}
    </span>
  );
}
