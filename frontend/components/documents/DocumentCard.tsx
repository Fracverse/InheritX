"use client";

import { useState } from "react";
import { Download, Loader2, Lock, Users } from "lucide-react";
import type {
  DocumentVersion,
  PlanDocument,
  PlanDocumentsAPI,
} from "@/app/lib/api/planDocuments";
import { formatAddress } from "@/util/address";
import { DocumentUploadForm } from "./DocumentUploadForm";
import { SharePicker } from "./SharePicker";

const STATUS: Record<DocumentVersion["status"], { label: string; cls: string }> =
  {
    processing: {
      label: "Processing",
      cls: "border-yellow-500/20 bg-yellow-500/10 text-yellow-400",
    },
    available: {
      label: "Available",
      cls: "border-emerald-500/20 bg-emerald-500/10 text-emerald-400",
    },
    failed: {
      label: "Failed",
      cls: "border-red-500/20 bg-red-500/10 text-red-400",
    },
  };

const actionClass =
  "rounded-xl border border-white/10 px-3 py-1.5 text-xs text-slate-300 hover:bg-white/5 disabled:opacity-40";

function formatSize(bytes: number): string {
  return bytes < 1024 * 1024
    ? `${Math.max(1, Math.round(bytes / 1024))} KB`
    : `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function accessLabel(document: PlanDocument, canManage: boolean): string {
  if (!canManage) return "Shared with you";
  if (document.access === "owner_only") return "Owner only";
  const count = document.shared_with.length;
  return `Shared with ${count} wallet${count === 1 ? "" : "s"}`;
}

export function DocumentCard({
  api,
  planId,
  document,
  canManage,
  shareOptions,
  onChange,
}: {
  api: PlanDocumentsAPI;
  planId: string;
  document: PlanDocument;
  canManage: boolean;
  shareOptions: string[];
  onChange: (document: PlanDocument) => void;
}) {
  const [panel, setPanel] = useState<"version" | "access" | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [busy, setBusy] = useState<"access" | number | null>(null);
  const [error, setError] = useState("");
  const AccessIcon = document.access === "owner_only" ? Lock : Users;
  // The newest version people can actually open, not a pending or failed one.
  const current = document.versions.find(
    (version) => version.status === "available",
  )?.version;

  const run = async (
    action: "access" | number,
    task: () => Promise<void>,
  ) => {
    setBusy(action);
    setError("");
    try {
      await task();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong.");
    } finally {
      setBusy(null);
    }
  };

  return (
    <article
      aria-label={document.title}
      className="space-y-4 rounded-2xl border border-white/[0.08] bg-white/[0.03] p-5"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <h3 className="min-w-0 break-words text-sm font-semibold text-white">
          {document.title}
        </h3>
        <span
          title={document.shared_with.join("\n") || undefined}
          className="inline-flex items-center gap-1.5 rounded-lg border border-white/10 px-2 py-1 text-xs text-slate-400"
        >
          <AccessIcon size={12} aria-hidden="true" />
          {accessLabel(document, canManage)}
        </span>
      </div>

      <ul className="divide-y divide-white/5">
        {document.versions.map((version) => (
          <li
            key={version.version}
            className="flex flex-wrap items-center gap-3 py-3"
          >
            <div className="min-w-0 flex-1">
              <p className="break-all text-sm text-slate-200">
                <span className="font-semibold">v{version.version}</span>{" "}
                {version.filename}
                {version.version === current && (
                  <span className="ml-2 text-xs text-[#33C5E0]">Current</span>
                )}
              </p>
              <p className="mt-0.5 text-xs text-slate-500">
                {new Date(version.created_at).toLocaleString()} ·{" "}
                {formatSize(version.size_bytes)} ·{" "}
                <span title={`SHA-256: ${version.sha256}`} className="font-mono">
                  {version.sha256.slice(0, 8)}
                </span>{" "}
                · by {formatAddress(version.uploaded_by)}
              </p>
              {version.failure_reason && (
                <p className="mt-0.5 text-xs text-red-300">
                  {version.failure_reason}. Upload a new version to try again.
                </p>
              )}
            </div>
            <span
              className={`rounded-lg border px-2 py-1 text-xs ${STATUS[version.status].cls}`}
            >
              {STATUS[version.status].label}
            </span>
            {version.status === "available" && (
              <button
                type="button"
                aria-label={`Download ${document.title} version ${version.version}`}
                disabled={busy !== null}
                onClick={() =>
                  run(version.version, () =>
                    api.download(planId, document.id, version),
                  )
                }
                className={actionClass}
              >
                {busy === version.version ? (
                  <Loader2
                    size={14}
                    className="animate-spin motion-reduce:animate-none"
                  />
                ) : (
                  <Download size={14} />
                )}
              </button>
            )}
          </li>
        ))}
      </ul>

      {error && (
        <p role="alert" className="text-xs text-red-300">
          {error}
        </p>
      )}

      {canManage && panel === null && (
        <div className="flex gap-2">
          <button
            type="button"
            className={actionClass}
            onClick={() => setPanel("version")}
          >
            New version
          </button>
          <button
            type="button"
            className={actionClass}
            onClick={() => {
              setSelected(document.shared_with);
              setPanel("access");
            }}
          >
            Change access
          </button>
        </div>
      )}
      {panel === "version" && (
        <DocumentUploadForm
          api={api}
          planId={planId}
          shareOptions={shareOptions}
          target={document}
          onCancel={() => setPanel(null)}
          onUploaded={(updated) => {
            setPanel(null);
            onChange(updated);
          }}
        />
      )}
      {panel === "access" && (
        <div className="space-y-3">
          <SharePicker
            // Keep wallets that already have access visible, even if they are
            // no longer beneficiaries, so they can be removed.
            options={[...new Set([...document.shared_with, ...shareOptions])]}
            selected={selected}
            onChange={setSelected}
            disabled={busy !== null}
          />
          <div className="flex gap-2">
            <button
              type="button"
              className={actionClass}
              disabled={busy !== null}
              onClick={() =>
                run("access", async () => {
                  onChange(await api.setAccess(planId, document.id, selected));
                  setPanel(null);
                })
              }
            >
              Save access
            </button>
            <button
              type="button"
              className={actionClass}
              disabled={busy !== null}
              onClick={() => setPanel(null)}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
    </article>
  );
}
