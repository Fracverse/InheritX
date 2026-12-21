"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { useParams } from "next/navigation";
import Link from "next/link";
import { AlertCircle, ArrowLeft, RefreshCw } from "lucide-react";
import { plansAPI, type ExecutionStatus } from "@/app/lib/api/plans";
import { ExecutionStatusView } from "@/components/plans/ExecutionStatusView";

const POLL_INTERVAL_MS = 15_000;

export default function ExecutionStatusPage() {
  const { planId } = useParams<{ planId: string }>();
  // Keyed so that switching plans never shows the previous plan's progress.
  return <ExecutionStatusLoader key={planId} planId={planId} />;
}

function ExecutionStatusLoader({ planId }: { planId: string }) {
  const [status, setStatus] = useState<ExecutionStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const inFlight = useRef(false);
  const mounted = useRef(false);

  const load = useCallback(async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    setLoading(true);
    try {
      const next = await plansAPI.getExecutionStatus(planId);
      if (!mounted.current) return;
      setStatus(next);
      setError(null);
    } catch (err) {
      if (!mounted.current) return;
      setError(err instanceof Error ? err.message : "Failed to load execution status.");
    } finally {
      inFlight.current = false;
      if (mounted.current) setLoading(false);
    }
  }, [planId]);

  useEffect(() => {
    mounted.current = true;
    void load();
    return () => {
      mounted.current = false;
    };
  }, [load]);

  const finished = status?.overall === "completed" || status?.overall === "cancelled";
  useEffect(() => {
    if (finished) return;
    const interval = window.setInterval(() => {
      if (!document.hidden) void load();
    }, POLL_INTERVAL_MS);
    return () => window.clearInterval(interval);
  }, [finished, load]);

  return (
    <div className="animate-fade-in space-y-5 max-w-3xl">
      <div className="flex items-center gap-3">
        <Link
          href={`/asset-owner/plans/${encodeURIComponent(planId)}`}
          className="p-2 rounded-xl border border-white/10 text-slate-400 hover:text-white hover:bg-white/5 transition-colors"
          aria-label="Back to plan"
        >
          <ArrowLeft size={15} />
        </Link>
        <div className="flex-1 min-w-0">
          <h1 className="text-xl font-semibold text-white">Execution Status</h1>
          <p className="text-xs text-slate-500 font-mono mt-0.5 truncate">{planId}</p>
        </div>
        <button
          type="button"
          onClick={() => void load()}
          disabled={loading}
          className="flex items-center gap-1.5 px-3 py-2 rounded-xl text-xs font-medium bg-white/5 text-slate-300 border border-white/10 hover:bg-white/10 transition-colors disabled:opacity-50"
        >
          <RefreshCw size={12} className={loading ? "animate-spin" : ""} /> Refresh
        </button>
      </div>

      {error && (
        <div
          role="alert"
          className="flex items-start gap-2.5 p-3.5 rounded-xl bg-red-500/10 border border-red-500/20 text-red-300 text-xs"
        >
          <AlertCircle size={16} className="flex-shrink-0" />
          <div>
            <p className="font-semibold">
              {status ? "Could not refresh. Showing the last known status." : "Could not load the execution status."}
            </p>
            <p className="mt-0.5">{error}</p>
          </div>
        </div>
      )}

      {status ? (
        <ExecutionStatusView status={status} />
      ) : (
        !error && (
          <div role="status" aria-label="Loading execution status" className="space-y-4">
            <div className="h-24 rounded-2xl bg-white/5 animate-pulse" />
            <div className="h-72 rounded-2xl bg-white/5 animate-pulse" />
          </div>
        )
      )}
    </div>
  );
}
