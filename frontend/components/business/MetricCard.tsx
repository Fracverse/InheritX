import type { LucideIcon } from "lucide-react";

interface MetricCardProps {
  label: string;
  value: number;
  detail?: string;
  icon: LucideIcon;
}

export function MetricCard({ label, value, detail, icon: Icon }: MetricCardProps) {
  return (
    <div className="flex items-start gap-3 rounded-2xl border border-white/[0.08] bg-white/[0.03] p-4">
      <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-[#33C5E0]/10 text-[#33C5E0]">
        <Icon size={16} aria-hidden="true" />
      </span>
      <dl className="min-w-0">
        <dt className="text-xs text-slate-400">{label}</dt>
        <dd className="mt-0.5 text-xl font-semibold text-white">{value.toLocaleString()}</dd>
        {detail && <dd className="mt-0.5 text-xs text-slate-500">{detail}</dd>}
      </dl>
    </div>
  );
}
