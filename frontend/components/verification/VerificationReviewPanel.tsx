"use client";

import { useState } from "react";
import type {
  BusinessVerification,
  VerificationDocumentType,
} from "@/app/lib/api/businessVerification";
import {
  downloadEvidence,
  reviewVerification,
  type VerificationDecision,
} from "@/app/lib/api/businessVerificationReview";
import { saveBlob } from "@/app/lib/saveBlob";
import { AdminErrorBanner } from "@/components/admin/AdminErrorBanner";
import { VerificationStatusPanel } from "@/components/verification/VerificationStatusPanel";
import { describeAdminError } from "@/lib/adminErrors";

/** The evidence for one business and the reviewer's decision on it. */
export function VerificationReviewPanel({
  verification,
  onReviewed,
}: {
  verification: BusinessVerification;
  onReviewed: (updated: BusinessVerification) => void;
}) {
  const [feedback, setFeedback] = useState("");
  const [requested, setRequested] = useState<VerificationDocumentType[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const { business_id: businessId, requirements, documents } = verification;
  const labelFor = (type: VerificationDocumentType) =>
    requirements.find((item) => item.document_type === type)?.label ?? type;

  async function decide(decision: VerificationDecision["decision"]) {
    setBusy(true);
    setError("");
    try {
      const updated = await reviewVerification(businessId, {
        decision,
        feedback,
        requested_documents: decision === "request_documents" ? requested : [],
      });
      setFeedback("");
      setRequested([]);
      onReviewed(updated);
    } catch (cause) {
      setError(describeAdminError(cause, "Saving the decision"));
    } finally {
      setBusy(false);
    }
  }

  const needsFeedback = busy || !feedback.trim();

  return (
    <section
      aria-label={`Review ${verification.business_name}`}
      className="space-y-4 rounded-xl border border-white/10 p-5"
    >
      <header>
        <h2 className="text-xl font-medium">{verification.business_name}</h2>
        <p className="text-sm text-slate-400">
          {verification.registration_number} · {verification.country}
        </p>
      </header>
      {error && (
        <AdminErrorBanner message={error} onDismiss={() => setError("")} />
      )}
      <VerificationStatusPanel
        verification={verification}
        labelFor={labelFor}
        audience="reviewer"
      />
      <div>
        <h3 className="font-medium">Evidence</h3>
        <ul className="space-y-1 text-sm">
          {documents.map((document) => (
            <li key={document.id}>
              {labelFor(document.document_type)}:{" "}
              <button
                type="button"
                className="text-violet-300 underline"
                onClick={() =>
                  void downloadEvidence(businessId, document.id)
                    .then((blob) => saveBlob(blob, document.filename))
                    .catch((cause) =>
                      setError(describeAdminError(cause, "Downloading the file")),
                    )
                }
              >
                {document.filename}
              </button>
            </li>
          ))}
        </ul>
      </div>
      {verification.status === "submitted" && (
        <div className="space-y-3">
          <label className="block text-sm">
            Feedback for the owner (required unless approving)
            <textarea
              value={feedback}
              maxLength={2000}
              rows={3}
              onChange={(event) => setFeedback(event.target.value)}
              className="mt-1 w-full rounded-lg border border-white/10 bg-[#0d1117] px-3 py-2"
            />
          </label>
          <fieldset className="text-sm">
            <legend>Documents to request</legend>
            {requirements.map(({ document_type: type, label }) => (
              <label key={type} className="block">
                <input
                  type="checkbox"
                  checked={requested.includes(type)}
                  onChange={(event) =>
                    setRequested(
                      event.target.checked
                        ? [...requested, type]
                        : requested.filter((item) => item !== type),
                    )
                  }
                />{" "}
                {label}
              </label>
            ))}
          </fieldset>
          <div className="flex flex-wrap gap-3">
            <button
              type="button"
              // Requested documents only make sense with the request decision.
              disabled={busy || requested.length > 0}
              onClick={() => void decide("approve")}
              className="rounded bg-violet-500 px-4 py-2 disabled:opacity-50"
            >
              Approve
            </button>
            <button
              type="button"
              disabled={needsFeedback}
              onClick={() => void decide("request_documents")}
              className="rounded border border-white/20 px-4 py-2 disabled:opacity-50"
            >
              Request more information
            </button>
            <button
              type="button"
              disabled={needsFeedback || requested.length > 0}
              onClick={() => void decide("reject")}
              className="rounded border border-red-400/40 px-4 py-2 disabled:opacity-50"
            >
              Reject
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
