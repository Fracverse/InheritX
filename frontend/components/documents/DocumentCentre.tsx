"use client";

import { useState } from "react";
import { Loader2, Lock, RefreshCw, Upload } from "lucide-react";
import {
  DOCUMENT_CATEGORIES,
  type DocumentCategory,
  type PlanDocument,
  type PlanDocumentList,
  type PlanDocumentsAPI,
} from "@/app/lib/api/planDocuments";
import { DocumentCard } from "./DocumentCard";
import { DocumentUploadForm } from "./DocumentUploadForm";

export function DocumentCentre({
  api,
  planId,
  shareOptions,
}: {
  api: PlanDocumentsAPI;
  planId: string;
  /** Wallets the owner can share documents with. */
  shareOptions: string[];
}) {
  const [data, setData] = useState<PlanDocumentList | null>(null);
  const [filter, setFilter] = useState<DocumentCategory | "all">("all");
  const [loading, setLoading] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [error, setError] = useState("");

  const load = async () => {
    setLoading(true);
    setError("");
    try {
      setData(await api.list(planId));
    } catch (err) {
      // Access may have been revoked, so don't keep showing the old list.
      setData(null);
      setError(
        err instanceof Error ? err.message : "Unable to load documents.",
      );
    } finally {
      setLoading(false);
    }
  };

  // Merge the server's copy rather than reloading, which would need another
  // wallet signature.
  const upsert = (document: PlanDocument) =>
    setData(
      (previous) =>
        previous && {
          ...previous,
          documents: previous.documents.some(({ id }) => id === document.id)
            ? previous.documents.map((item) =>
                item.id === document.id ? document : item,
              )
            : [document, ...previous.documents],
        },
    );

  if (!data) {
    return (
      <div className="flex flex-col items-center gap-4 rounded-2xl border border-white/[0.08] bg-white/[0.03] px-5 py-12 text-center">
        <Lock size={24} className="text-[#33C5E0]" aria-hidden="true" />
        <p className="max-w-sm text-sm text-slate-400">
          Confirm your identity to see the documents you are allowed to access.
          Your wallet may ask you to sign each request.
        </p>
        {error && (
          <p role="alert" className="text-sm text-red-300">
            {error}
          </p>
        )}
        <button
          type="button"
          onClick={load}
          disabled={loading}
          className="flex items-center gap-2 rounded-xl bg-[#33C5E0] px-4 py-2 text-sm font-medium text-black disabled:opacity-40"
        >
          {loading && (
            <Loader2
              size={14}
              className="animate-spin motion-reduce:animate-none"
              aria-hidden="true"
            />
          )}
          {loading ? "Loading documents…" : "View documents"}
        </button>
      </div>
    );
  }

  const groups = DOCUMENT_CATEGORIES.map((category) => ({
    ...category,
    documents: data.documents.filter((item) => item.category === category.id),
  }));

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div
          role="group"
          aria-label="Filter by category"
          className="flex flex-wrap gap-2"
        >
          {[
            {
              id: "all" as const,
              label: "All",
              documents: data.documents,
            },
            ...groups,
          ].map(({ id, label, documents }) => (
            <button
              key={id}
              type="button"
              aria-pressed={filter === id}
              onClick={() => setFilter(id)}
              className={`rounded-xl border px-3 py-1.5 text-xs ${
                filter === id
                  ? "border-[#33C5E0]/20 bg-[#33C5E0]/10 text-[#33C5E0]"
                  : "border-white/10 text-slate-400 hover:bg-white/5"
              }`}
            >
              {label} ({documents.length})
            </button>
          ))}
        </div>
        <div className="flex gap-2">
          <button
            type="button"
            onClick={load}
            disabled={loading || uploading}
            className="flex items-center gap-1.5 rounded-xl border border-white/10 px-3 py-2 text-xs text-slate-300 disabled:opacity-40"
          >
            <RefreshCw
              size={12}
              className={
                loading ? "animate-spin motion-reduce:animate-none" : ""
              }
              aria-hidden="true"
            />
            Refresh
          </button>
          {data.can_manage && !uploading && (
            <button
              type="button"
              onClick={() => setUploading(true)}
              className="flex items-center gap-1.5 rounded-xl bg-[#33C5E0] px-3 py-2 text-xs font-medium text-black"
            >
              <Upload size={12} aria-hidden="true" /> Add document
            </button>
          )}
        </div>
      </div>

      {uploading && (
        <DocumentUploadForm
          api={api}
          planId={planId}
          shareOptions={shareOptions}
          onCancel={() => setUploading(false)}
          onUploaded={(document) => {
            setUploading(false);
            setFilter("all");
            upsert(document);
          }}
        />
      )}

      {groups
        .filter(({ id }) => filter === "all" || filter === id)
        .map(({ id, label, documents }) => (
          <section key={id} aria-label={label} className="space-y-3">
            <h2 className="text-sm font-semibold text-white">{label}</h2>
            {documents.length === 0 ? (
              <p className="text-xs text-slate-500">
                {data.can_manage
                  ? "No documents yet."
                  : "Nothing here is shared with you."}
              </p>
            ) : (
              documents.map((document) => (
                <DocumentCard
                  key={document.id}
                  api={api}
                  planId={planId}
                  document={document}
                  canManage={data.can_manage}
                  shareOptions={shareOptions}
                  onChange={upsert}
                />
              ))
            )}
          </section>
        ))}
    </div>
  );
}
