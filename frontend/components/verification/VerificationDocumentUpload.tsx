"use client";

import { useState } from "react";
import {
  VERIFICATION_ACCEPT,
  validateVerificationFile,
  type VerificationDocument,
} from "@/app/lib/api/businessVerification";

type Requirement = { label: string; description: string; required: boolean };

/** One requirement: what it is, what was supplied, and an upload control. */
export function VerificationDocumentUpload({
  requirement,
  documents,
  missing,
  requested,
  canUpload,
  onUpload,
  onDownload,
}: {
  requirement: Requirement;
  documents: VerificationDocument[];
  missing: boolean;
  requested: boolean;
  canUpload: boolean;
  onUpload: (file: File, onProgress: (fraction: number) => void) => Promise<void>;
  onDownload: (document: VerificationDocument) => void;
}) {
  const [progress, setProgress] = useState<number | null>(null);
  const [error, setError] = useState("");
  const [uploaded, setUploaded] = useState("");
  const { label } = requirement;

  const upload = async (file: File) => {
    const problem = validateVerificationFile(file);
    setError(problem ?? "");
    setUploaded("");
    if (problem) return;
    setProgress(0);
    try {
      await onUpload(file, setProgress);
      setUploaded(file.name);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Upload failed.");
    } finally {
      setProgress(null);
    }
  };

  const percent = Math.round((progress ?? 0) * 100);
  const state = missing
    ? "Missing"
    : documents.length > 0
      ? "Provided"
      : "Optional";

  return (
    <li className="space-y-3 rounded-xl border border-white/10 bg-white/[0.03] p-4">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 className="font-medium">
            {label}
            {requirement.required && (
              <span className="text-xs text-slate-400"> (required)</span>
            )}
          </h3>
          <p className="text-sm text-slate-400">{requirement.description}</p>
        </div>
        <span
          className={`rounded-full border px-3 py-1 text-xs ${
            missing
              ? "border-amber-400/40 text-amber-200"
              : "border-white/15 text-slate-200"
          }`}
        >
          {state}
        </span>
      </div>
      {requested && missing && (
        <p className="text-sm text-amber-200">
          The reviewer asked for a new document of this type.
        </p>
      )}
      {documents.length > 0 && (
        <ul className="space-y-1 text-sm">
          {documents.map((document) => (
            <li key={document.id}>
              <button
                type="button"
                onClick={() => onDownload(document)}
                className="text-primary underline"
              >
                {document.filename}
              </button>{" "}
              <span className="text-xs text-slate-400">
                uploaded {new Date(document.uploaded_at).toLocaleString()}
              </span>
            </li>
          ))}
        </ul>
      )}
      {canUpload && (
        <label className="block text-sm text-slate-300">
          {documents.length > 0 ? "Add another file" : "Upload a file"} (PDF, PNG
          or JPEG, up to 10 MB)
          <input
            type="file"
            aria-label={`Upload ${label}`}
            accept={VERIFICATION_ACCEPT}
            disabled={progress !== null}
            className="mt-1 block w-full rounded-lg border border-white/10 bg-[#0d1117] px-3 py-2"
            onChange={(event) => {
              const file = event.target.files?.[0];
              // Cleared so choosing the same file again after an error works.
              event.target.value = "";
              if (file) void upload(file);
            }}
          />
        </label>
      )}
      {progress !== null && (
        <div role="status" className="text-sm">
          <progress
            aria-label={`${label} upload progress`}
            max={100}
            value={percent}
            className="w-full"
          />
          {percent === 100 ? "Processing…" : `Uploading ${percent}%`}
        </div>
      )}
      {uploaded && <p role="status">{uploaded} was uploaded.</p>}
      {error && (
        <p role="alert" className="text-sm text-red-300">
          {error}
        </p>
      )}
    </li>
  );
}
