"use client";

import Link from "next/link";
import { useParams } from "next/navigation";
import { useEffect, useMemo, useState } from "react";
import {
  downloadVerificationDocument,
  getVerification,
  submitVerification,
  uploadVerificationDocument,
  type BusinessVerification,
  type VerificationDocument,
  type VerificationDocumentType,
} from "@/app/lib/api/businessVerification";
import { saveBlob } from "@/app/lib/saveBlob";
import { VerificationDocumentUpload } from "@/components/verification/VerificationDocumentUpload";
import { VerificationStatusPanel } from "@/components/verification/VerificationStatusPanel";
import { useWallet } from "@/context/WalletContext";

export default function BusinessVerificationPage() {
  const { businessId } = useParams<{ businessId: string }>();
  const { address, signMessage, openModal } = useWallet();
  const signer = useMemo(
    () => (address ? { address, signMessage } : null),
    [address, signMessage],
  );
  const [verification, setVerification] = useState<BusinessVerification | null>(
    null,
  );
  const [reload, setReload] = useState(0);
  const [reply, setReply] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!signer) return;
    let live = true;
    getVerification(signer, businessId)
      .then((result) => {
        if (live) {
          setVerification(result);
          setError("");
        }
      })
      .catch((cause) => {
        if (live)
          setError(
            cause instanceof Error
              ? cause.message
              : "Could not load the verification status.",
          );
      });
    return () => {
      live = false;
    };
  }, [signer, businessId, reload]);

  const labelFor = (type: VerificationDocumentType) =>
    verification?.requirements.find((item) => item.document_type === type)
      ?.label ?? type;

  async function submit() {
    if (!signer) return;
    setBusy(true);
    setError("");
    try {
      setVerification(await submitVerification(signer, businessId, reply));
      setReply("");
    } catch (cause) {
      setError(
        cause instanceof Error ? cause.message : "Could not submit the evidence.",
      );
    } finally {
      setBusy(false);
    }
  }

  async function download(document: VerificationDocument) {
    if (!signer) return;
    setError("");
    try {
      saveBlob(
        await downloadVerificationDocument(signer, businessId, document.id),
        document.filename,
      );
    } catch (cause) {
      setError(
        cause instanceof Error ? cause.message : "Could not download this file.",
      );
    }
  }

  return (
    <main className="mx-auto max-w-3xl space-y-6 p-6 text-slate-100">
      <header className="space-y-2">
        <Link
          href={`/asset-owner/businesses/${encodeURIComponent(businessId)}`}
          className="text-sm text-primary underline"
        >
          Back to business profile
        </Link>
        <h1 className="text-3xl font-semibold">Ownership verification</h1>
        <p className="text-slate-300">
          Show that you have authority to set up a succession plan
          {verification ? ` for ${verification.business_name}` : ""}.
        </p>
      </header>

      {!signer && (
        <div className="space-y-3">
          <p>Connect the wallet that owns this business to continue.</p>
          <button
            type="button"
            onClick={openModal}
            className="rounded bg-primary px-4 py-2 font-medium text-slate-950"
          >
            Connect wallet
          </button>
        </div>
      )}
      {error && (
        <p role="alert" className="rounded border border-red-400/30 p-3">
          {error}
        </p>
      )}
      {signer && !verification && !error && (
        <p role="status">Loading verification status…</p>
      )}
      {signer && (verification || error) && (
        <button
          type="button"
          onClick={() => setReload((count) => count + 1)}
          className="text-sm text-primary underline"
        >
          Refresh status
        </button>
      )}

      {signer && verification && (
        <>
          <VerificationStatusPanel
            verification={verification}
            labelFor={labelFor}
          />
          <section className="space-y-3">
            <h2 className="text-lg font-medium">Requirements</h2>
            <ul className="space-y-3">
              {verification.requirements.map((requirement) => {
                const type = requirement.document_type;
                return (
                  <VerificationDocumentUpload
                    key={type}
                    requirement={requirement}
                    documents={verification.documents.filter(
                      (document) => document.document_type === type,
                    )}
                    missing={verification.missing_documents.includes(type)}
                    requested={verification.requested_documents.includes(type)}
                    canUpload={verification.can_submit_evidence}
                    onUpload={async (file, onProgress) =>
                      setVerification(
                        await uploadVerificationDocument(
                          signer,
                          businessId,
                          type,
                          file,
                          onProgress,
                        ),
                      )
                    }
                    onDownload={(document) => void download(document)}
                  />
                );
              })}
            </ul>
          </section>
          {verification.can_submit_evidence && (
            <section className="space-y-3">
              <label className="block">
                Message to the reviewer (optional)
                <textarea
                  value={reply}
                  maxLength={2000}
                  rows={3}
                  onChange={(event) => setReply(event.target.value)}
                  className="mt-1 w-full rounded-lg border border-white/10 bg-[#0d1117] px-3 py-2"
                />
              </label>
              <button
                type="button"
                disabled={busy || verification.missing_documents.length > 0}
                onClick={() => void submit()}
                className="rounded bg-primary px-4 py-2 font-medium text-slate-950 disabled:opacity-50"
              >
                {busy
                  ? "Submitting…"
                  : verification.reviewed_at
                    ? "Submit response"
                    : "Submit for verification"}
              </button>
            </section>
          )}
        </>
      )}
    </main>
  );
}
