"use client";

import Link from "next/link";
import { useCallback, useEffect, useState } from "react";
import {
  fetchInvitationStatuses,
  INVITATION_STATUS_LABELS,
  type InvitationStatus,
} from "@/app/lib/api/successorInvitations";
import type { WalletSigner } from "@/app/lib/api/walletSignature";
import type { SuccessorFields } from "./SuccessorForm";

interface SubmittedPlanProps {
  businessId: string;
  planId: string;
  successors: SuccessorFields[];
  signer: WalletSigner;
}

/** Shown after submission, with each successor's invitation status from the backend. */
export function SubmittedPlan({ businessId, planId, successors, signer }: SubmittedPlanProps) {
  const [statuses, setStatuses] = useState<Record<string, string> | null>(null);
  const [failed, setFailed] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setStatuses(await fetchInvitationStatuses(businessId, planId, signer));
      setFailed(false);
    } catch {
      setStatuses(null);
      setFailed(true);
    }
  }, [businessId, planId, signer]);

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- state is set after the request
    void refresh();
  }, [refresh]);

  const label = (email: string) => {
    // Never guess "not invited" when the backend could not be asked.
    if (!statuses) return failed ? "Status unavailable" : "Checking…";
    const status = statuses[email.toLowerCase()] ?? "pending";
    return INVITATION_STATUS_LABELS[status as InvitationStatus] ?? status;
  };

  return (
    <section className="space-y-4">
      <p role="status">
        Plan submitted for review ({planId}). Submission does not transfer asset ownership.
      </p>
      <Link
        href={`/asset-owner/business-plans/${encodeURIComponent(planId)}`}
        className="underline"
      >
        View plan details
      </Link>
      <h2>Successor invitations</h2>
      <ul className="space-y-2">
        {successors.map((successor) => (
          <li
            key={successor.email}
            className="flex justify-between gap-3 rounded border border-white/10 p-3"
          >
            <span>
              {successor.name} ({successor.email})
            </span>
            <span>{label(successor.email)}</span>
          </li>
        ))}
      </ul>
      {failed && <p role="alert">Could not load invitation statuses.</p>}
      <button
        type="button"
        onClick={() => void refresh()}
        className="rounded border border-white/20 px-3 py-2 text-sm"
      >
        Refresh status
      </button>
    </section>
  );
}
