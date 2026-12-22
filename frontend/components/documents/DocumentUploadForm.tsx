"use client";

import { useState, type FormEvent } from "react";
import { Loader2, Upload } from "lucide-react";
import {
  DOCUMENT_ACCEPT,
  DOCUMENT_CATEGORIES,
  validateDocumentFile,
  type DocumentCategory,
  type PlanDocument,
  type PlanDocumentsAPI,
  type UploadStage,
} from "@/app/lib/api/planDocuments";
import { SharePicker } from "./SharePicker";

const STAGE_LABELS: Record<UploadStage, string> = {
  reading: "Reading the file",
  authorizing: "Waiting for authorization",
  processing: "Uploading and processing",
};

const fieldClass =
  "mt-1 w-full rounded-lg border border-white/10 bg-[#0d1117] px-3 py-2 text-sm text-slate-200";

/** Uploads a new document or, when `target` is given, its next version. */
export function DocumentUploadForm({
  api,
  planId,
  shareOptions,
  target,
  onUploaded,
  onCancel,
}: {
  api: PlanDocumentsAPI;
  planId: string;
  shareOptions: string[];
  target?: PlanDocument;
  onUploaded: (document: PlanDocument) => void;
  onCancel: () => void;
}) {
  const [file, setFile] = useState<File | null>(null);
  const [title, setTitle] = useState("");
  const [category, setCategory] = useState<DocumentCategory>("registration");
  const [sharedWith, setSharedWith] = useState<string[]>([]);
  const [stage, setStage] = useState<UploadStage | null>(null);
  const [error, setError] = useState("");
  const busy = stage !== null;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!file || busy) return;
    setError("");
    try {
      const document = target
        ? await api.addVersion(planId, target.id, file, setStage)
        : await api.create(
            planId,
            file,
            { category, title: title.trim(), shared_with: sharedWith },
            setStage,
          );
      onUploaded(document);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Upload failed.");
      setStage(null);
    }
  };

  return (
    <form
      onSubmit={submit}
      aria-label={
        target ? `Upload new version of ${target.title}` : "Upload document"
      }
      className="space-y-4 rounded-2xl border border-white/[0.08] bg-white/[0.03] p-5"
    >
      {!target && (
        <div className="grid gap-4 sm:grid-cols-2">
          <label className="text-xs font-medium text-slate-300">
            Title
            <input
              required
              maxLength={200}
              value={title}
              disabled={busy}
              onChange={(event) => setTitle(event.target.value)}
              className={fieldClass}
            />
          </label>
          <label className="text-xs font-medium text-slate-300">
            Category
            <select
              value={category}
              disabled={busy}
              onChange={(event) =>
                setCategory(event.target.value as DocumentCategory)
              }
              className={fieldClass}
            >
              {DOCUMENT_CATEGORIES.map(({ id, label }) => (
                <option key={id} value={id}>
                  {label}
                </option>
              ))}
            </select>
          </label>
        </div>
      )}
      <label className="block text-xs font-medium text-slate-300">
        File (PDF, PNG or JPEG, up to 10 MB)
        <input
          type="file"
          accept={DOCUMENT_ACCEPT}
          disabled={busy}
          onChange={(event) => {
            const next = event.target.files?.[0] ?? null;
            const problem = next && validateDocumentFile(next);
            setError(problem || "");
            setFile(problem ? null : next);
          }}
          className={fieldClass}
        />
      </label>
      {!target && (
        <SharePicker
          options={shareOptions}
          selected={sharedWith}
          onChange={setSharedWith}
          disabled={busy}
        />
      )}
      {stage && (
        <p
          role="status"
          className="flex items-center gap-2 text-xs text-[#33C5E0]"
        >
          <Loader2
            size={14}
            className="animate-spin motion-reduce:animate-none"
            aria-hidden="true"
          />
          {STAGE_LABELS[stage]}…
        </p>
      )}
      {error && (
        <p role="alert" className="text-xs text-red-300">
          {error}
        </p>
      )}
      <div className="flex gap-2">
        <button
          type="submit"
          disabled={!file || busy}
          className="flex items-center gap-1.5 rounded-xl bg-[#33C5E0] px-3 py-2 text-xs font-medium text-black disabled:opacity-40"
        >
          <Upload size={12} aria-hidden="true" />
          {target ? "Upload version" : "Upload document"}
        </button>
        <button
          type="button"
          onClick={onCancel}
          disabled={busy}
          className="rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-300 disabled:opacity-40"
        >
          Cancel
        </button>
      </div>
    </form>
  );
}
