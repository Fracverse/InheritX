"use client";

import { useRef, useState } from "react";
import { CheckCircle2, FileText, Loader2, RotateCcw, UploadCloud, X, XCircle } from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import {
  businessDocumentAccept,
  uploadBusinessDocument,
  validateBusinessDocument,
  type BusinessDocumentKind,
} from "@/app/lib/api/businesses";

export interface UploadedDocument {
  id: string;
  filename: string;
}

interface Upload {
  key: number;
  file: File;
  status: "queued" | "signing" | "uploading" | "failed";
  progress: number;
  error?: string;
  /** Failed a check that uploading again cannot fix. */
  invalid?: boolean;
}

interface DocumentUploaderProps {
  kind: BusinessDocumentKind;
  label: string;
  hint: string;
  /** Files already stored, owned by the form. */
  documents: UploadedDocument[];
  max: number;
  error?: string;
  onUploaded: (document: UploadedDocument) => void;
  onRemove: (id: string) => void;
  /** Reports whether any file is still on its way. */
  onBusyChange: (busy: boolean) => void;
}

const isActive = (upload: Upload) => upload.status !== "failed";

function statusText(upload: Upload): string {
  switch (upload.status) {
    case "queued":
      return "Waiting";
    case "signing":
      return "Approve in your wallet";
    case "uploading":
      return upload.progress < 100 ? `Uploading ${upload.progress}%` : "Processing";
    case "failed":
      return upload.error ?? "Upload failed.";
  }
}

export function DocumentUploader({
  kind,
  label,
  hint,
  documents,
  max,
  error,
  onUploaded,
  onRemove,
  onBusyChange,
}: DocumentUploaderProps) {
  const { address, signMessage } = useWallet();
  const [uploads, setUploads] = useState<Upload[]>([]);
  const nextKey = useRef(0);
  // One at a time, so that wallet prompts do not pile up.
  const queue = useRef<Promise<void>>(Promise.resolve());
  const running = useRef(0);

  const patch = (key: number, change: Partial<Upload>) =>
    setUploads((current) =>
      current.map((upload) => (upload.key === key ? { ...upload, ...change } : upload)),
    );
  const discard = (key: number) =>
    setUploads((current) => current.filter((upload) => upload.key !== key));

  const run = async (key: number, file: File) => {
    try {
      if (!address) throw new Error("Connect your wallet to upload files.");
      patch(key, { status: "signing", progress: 0 });
      const signer = {
        address,
        signMessage: async (message: string) => {
          const signature = await signMessage(message);
          patch(key, { status: "uploading" });
          return signature;
        },
      };
      const id = await uploadBusinessDocument(signer, kind, file, (progress) =>
        patch(key, { progress }),
      );
      discard(key);
      onUploaded({ id, filename: file.name });
    } catch (cause) {
      patch(key, {
        status: "failed",
        error: cause instanceof Error && cause.message ? cause.message : "Upload failed.",
      });
    }
  };

  const enqueue = (key: number, file: File) => {
    running.current += 1;
    onBusyChange(true);
    queue.current = queue.current
      .then(() => run(key, file))
      .then(() => {
        running.current -= 1;
        if (running.current === 0) onBusyChange(false);
      });
  };

  const add = (files: File[]) => {
    // A single-file field replaces its file; others have a limited number of slots.
    let free = max === 1 ? 1 : max - documents.length - uploads.filter(isActive).length;
    const added = files.map((file): Upload => {
      const upload = { key: nextKey.current++, file, progress: 0 };
      const problem =
        validateBusinessDocument(kind, file) ??
        (free-- > 0 ? null : `You can attach at most ${max} ${max === 1 ? "file" : "files"}.`);
      return problem
        ? { ...upload, status: "failed", error: problem, invalid: true }
        : { ...upload, status: "queued" };
    });
    setUploads((current) => [...current, ...added]);
    added.filter(isActive).forEach(({ key, file }) => enqueue(key, file));
  };

  const retry = (upload: Upload) => {
    patch(upload.key, { status: "queued", error: undefined });
    enqueue(upload.key, upload.file);
  };

  const uploading = uploads.some(isActive);
  const full = max === 1 ? uploading : documents.length + uploads.filter(isActive).length >= max;

  return (
    <fieldset className="min-w-0 rounded-xl border border-dashed border-white/15 p-4">
      <legend className="px-1 text-sm font-semibold text-white">{label}</legend>
      <p className="text-xs text-slate-500">{hint}</p>
      <label
        className={`mt-3 inline-flex items-center gap-2 rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-200 focus-within:border-primary ${
          full ? "opacity-50" : "cursor-pointer hover:bg-white/5"
        }`}
      >
        <UploadCloud size={14} aria-hidden="true" />
        {max === 1 && documents.length > 0 ? "Replace file" : max === 1 ? "Choose file" : "Choose files"}
        <input
          type="file"
          aria-label={label}
          className="sr-only"
          accept={businessDocumentAccept(kind)}
          multiple={max > 1}
          disabled={full}
          onChange={(event) => {
            add(Array.from(event.target.files ?? []));
            // Lets the same file be chosen again.
            event.target.value = "";
          }}
        />
      </label>
      {error && <p className="mt-2 text-xs text-red-300">{error}</p>}

      {(documents.length > 0 || uploads.length > 0) && (
        <ul className="mt-3 space-y-2">
          {documents.map((document) => (
            <li key={document.id} className="flex items-center gap-2 rounded-lg bg-white/5 px-3 py-2 text-xs">
              <FileText size={14} aria-hidden="true" className="shrink-0 text-slate-400" />
              <span className="min-w-0 flex-1 truncate text-slate-200">{document.filename}</span>
              <span className="inline-flex items-center gap-1 text-emerald-300">
                <CheckCircle2 size={13} aria-hidden="true" /> Uploaded
              </span>
              <button
                type="button"
                aria-label={`Remove ${document.filename}`}
                onClick={() => onRemove(document.id)}
                className="p-1 text-slate-400 hover:text-white"
              >
                <X size={13} aria-hidden="true" />
              </button>
            </li>
          ))}
          {uploads.map((upload) => (
            <li key={upload.key} className="rounded-lg bg-white/5 px-3 py-2 text-xs">
              <div className="flex items-center gap-2">
                {isActive(upload) ? (
                  <Loader2 size={14} aria-hidden="true" className="shrink-0 animate-spin text-[#33C5E0]" />
                ) : (
                  <XCircle size={14} aria-hidden="true" className="shrink-0 text-red-300" />
                )}
                <span className="min-w-0 flex-1 truncate text-slate-200">{upload.file.name}</span>
                <span role="status" className={isActive(upload) ? "text-slate-400" : "text-red-300"}>
                  {statusText(upload)}
                </span>
                {upload.status === "failed" && (
                  <>
                    {!upload.invalid && (
                      <button
                        type="button"
                        aria-label={`Retry ${upload.file.name}`}
                        onClick={() => retry(upload)}
                        className="p-1 text-slate-300 hover:text-white"
                      >
                        <RotateCcw size={13} aria-hidden="true" />
                      </button>
                    )}
                    <button
                      type="button"
                      aria-label={`Dismiss ${upload.file.name}`}
                      onClick={() => discard(upload.key)}
                      className="p-1 text-slate-400 hover:text-white"
                    >
                      <X size={13} aria-hidden="true" />
                    </button>
                  </>
                )}
              </div>
              {isActive(upload) && (
                <div
                  role="progressbar"
                  aria-label={`Upload progress for ${upload.file.name}`}
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={upload.progress}
                  className="mt-2 h-1 overflow-hidden rounded-full bg-white/10"
                >
                  <div
                    className="h-full bg-[#33C5E0] transition-[width]"
                    style={{ width: `${upload.progress}%` }}
                  />
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </fieldset>
  );
}
