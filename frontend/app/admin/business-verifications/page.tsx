"use client";

import { useEffect, useState } from "react";
import type {
  BusinessVerification,
  VerificationStatus,
} from "@/app/lib/api/businessVerification";
import {
  getVerificationForReview,
  listVerifications,
  type VerificationQueueItem,
} from "@/app/lib/api/businessVerificationReview";
import { AdminErrorBanner } from "@/components/admin/AdminErrorBanner";
import { VerificationReviewPanel } from "@/components/verification/VerificationReviewPanel";
import { describeAdminError } from "@/lib/adminErrors";

const FILTERS: Array<{ status: VerificationStatus; label: string }> = [
  { status: "submitted", label: "Waiting for review" },
  { status: "more_information_required", label: "Waiting for the owner" },
  { status: "approved", label: "Approved" },
  { status: "rejected", label: "Rejected" },
];

export default function BusinessVerificationQueuePage() {
  const [status, setStatus] = useState<VerificationStatus>("submitted");
  const [reload, setReload] = useState(0);
  const [queue, setQueue] = useState<VerificationQueueItem[] | null>(null);
  const [selected, setSelected] = useState<BusinessVerification | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    let live = true;
    listVerifications(status)
      .then((items) => {
        if (live) setQueue(items);
      })
      .catch((cause) => {
        if (live) setError(describeAdminError(cause, "Loading verifications"));
      });
    return () => {
      live = false;
    };
  }, [status, reload]);

  const refresh = () => {
    setError("");
    setQueue(null);
    setReload((count) => count + 1);
  };

  async function open(businessId: string) {
    setError("");
    try {
      setSelected(await getVerificationForReview(businessId));
    } catch (cause) {
      setError(describeAdminError(cause, "Opening this verification"));
    }
  }

  return (
    <div className="space-y-6 text-slate-100">
      <header>
        <h1 className="text-2xl font-semibold">Business verification</h1>
        <p className="text-sm text-slate-400">
          Check ownership evidence before a business can submit or activate a
          succession plan.
        </p>
      </header>
      {error && <AdminErrorBanner message={error} onRetry={refresh} />}
      <label className="block text-sm">
        Show
        <select
          className="ml-2 rounded bg-slate-900 p-2"
          value={status}
          onChange={(event) => {
            setSelected(null);
            setError("");
            setQueue(null);
            setStatus(event.target.value as VerificationStatus);
          }}
        >
          {FILTERS.map((filter) => (
            <option key={filter.status} value={filter.status}>
              {filter.label}
            </option>
          ))}
        </select>
      </label>
      {!queue && !error && <p role="status">Loading verifications…</p>}
      {queue?.length === 0 && <p>No businesses in this list.</p>}
      <ul className="space-y-2">
        {queue?.map((item) => (
          <li key={item.business_id}>
            <button
              type="button"
              onClick={() => void open(item.business_id)}
              className="w-full rounded-xl border border-white/10 p-3 text-left hover:bg-white/5"
            >
              {item.business_name}
              {item.submitted_at && (
                <span className="block text-xs text-slate-400">
                  Submitted {new Date(item.submitted_at).toLocaleString()}
                </span>
              )}
            </button>
          </li>
        ))}
      </ul>
      {selected && (
        <VerificationReviewPanel
          key={selected.business_id}
          verification={selected}
          onReviewed={(updated) => {
            setSelected(updated);
            refresh();
          }}
        />
      )}
    </div>
  );
}
