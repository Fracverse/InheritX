import type {
  BusinessVerification,
  VerificationDocumentType,
  VerificationStatus,
} from "@/app/lib/api/businessVerification";

const STATUS: Record<VerificationStatus, { label: string; detail: string }> = {
  not_submitted: {
    label: "Not submitted",
    detail:
      "Upload the required documents and submit them. Succession plans cannot be submitted or activated until ownership is approved.",
  },
  submitted: {
    label: "Under review",
    detail:
      "Your evidence is with a reviewer. Succession plans stay blocked until it is approved.",
  },
  more_information_required: {
    label: "More information required",
    detail:
      "Answer the reviewer below, then submit again. Succession plans stay blocked until ownership is approved.",
  },
  approved: {
    label: "Approved",
    detail:
      "Ownership is verified, so succession plans for this business can be submitted.",
  },
  rejected: {
    label: "Rejected",
    detail:
      "The evidence was not accepted. You can add documents or a message and submit again.",
  },
};

const ACTIONS = {
  submitted: "Evidence submitted",
  documents_requested: "More documents requested",
  approved: "Ownership approved",
  rejected: "Evidence rejected",
} as const;

export function VerificationStatusPanel({
  verification,
  labelFor,
  audience = "owner",
}: {
  verification: BusinessVerification;
  labelFor: (type: VerificationDocumentType) => string;
  /** The guidance under the status is written for the owner. */
  audience?: "owner" | "reviewer";
}) {
  const { status, feedback, missing_documents, history } = verification;
  const { label, detail } = STATUS[status];
  return (
    <section
      aria-label="Verification status"
      className="space-y-3 rounded-xl border border-white/10 bg-white/[0.03] p-5"
    >
      <h2 className="text-lg font-medium">Status: {label}</h2>
      {audience === "owner" && (
        <p className="text-sm text-slate-300">{detail}</p>
      )}
      {feedback && (
        <div className="rounded border border-amber-400/30 p-3">
          <h3 className="text-sm font-medium">Reviewer feedback</h3>
          <p className="whitespace-pre-wrap text-sm">{feedback}</p>
        </div>
      )}
      {missing_documents.length > 0 && (
        <div>
          <h3 className="text-sm font-medium">Missing documents</h3>
          <ul className="list-disc pl-5 text-sm">
            {missing_documents.map((type) => (
              <li key={type}>{labelFor(type)}</li>
            ))}
          </ul>
        </div>
      )}
      {history.length > 0 && (
        <details>
          <summary className="cursor-pointer text-sm">History</summary>
          <ol className="mt-2 space-y-2 text-sm">
            {history.map((event) => (
              <li key={event.id}>
                {ACTIONS[event.action]} ·{" "}
                {new Date(event.created_at).toLocaleString()}
                {event.message && (
                  <p className="whitespace-pre-wrap text-slate-400">
                    {event.message}
                  </p>
                )}
              </li>
            ))}
          </ol>
        </details>
      )}
    </section>
  );
}
