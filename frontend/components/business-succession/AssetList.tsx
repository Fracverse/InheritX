"use client";

import Link from "next/link";
import { useState } from "react";
import type { BusinessAsset } from "@/app/lib/api/businessAssets";
import { categoryLabel, holdingLabel, valueLabel } from "@/app/lib/businessAssetDisplay";

const BUTTON = "rounded border border-white/20 px-3 py-2 text-sm disabled:opacity-40";

interface AssetListProps {
  assets: BusinessAsset[];
  onEdit: (asset: BusinessAsset) => void;
  onArchive: (asset: BusinessAsset) => void;
  onUpload: (asset: BusinessAsset, file: File) => Promise<unknown>;
}

export function AssetList({ assets, ...actions }: AssetListProps) {
  return (
    <ul className="space-y-3">
      {assets.map((asset) => (
        <AssetListItem key={asset.id} asset={asset} {...actions} />
      ))}
    </ul>
  );
}

function AssetListItem({
  asset,
  onEdit,
  onArchive,
  onUpload,
}: Omit<AssetListProps, "assets"> & { asset: BusinessAsset }) {
  const [upload, setUpload] = useState<{ state: "busy" | "done" | "failed"; text: string } | null>(
    null,
  );
  const isAssigned = asset.plans.some((plan) => plan.blocks_removal);

  async function send(file: File) {
    setUpload({ state: "busy", text: `Uploading ${file.name}…` });
    try {
      await onUpload(asset, file);
      setUpload({ state: "done", text: `${file.name} uploaded.` });
    } catch (error) {
      const reason = error instanceof Error ? error.message : "Try again.";
      setUpload({ state: "failed", text: `${file.name} was not uploaded. ${reason}` });
    }
  }

  return (
    <li className="space-y-3 rounded-xl border border-white/10 p-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h3 className="font-medium">
            <Link href={`/asset-owner/assets/${encodeURIComponent(asset.id)}`} className="hover:underline">
              {asset.name}
            </Link>
          </h3>
          <p className="text-sm text-white/60">
            {categoryLabel(asset.category)} · {holdingLabel(asset)} · {valueLabel(asset)}
          </p>
          {asset.identifier && <p className="text-sm text-white/60">Reference: {asset.identifier}</p>}
          {asset.description && <p className="mt-1 text-sm text-white/70">{asset.description}</p>}
        </div>
        <div className="flex flex-wrap gap-2">
          <label
            className={`${BUTTON} focus-within:ring-2 ${upload?.state === "busy" ? "opacity-40" : "cursor-pointer"}`}
          >
            Upload evidence
            <input
              type="file"
              aria-label={`Upload evidence for ${asset.name}`}
              accept="application/pdf,image/jpeg,image/png"
              disabled={upload?.state === "busy"}
              className="sr-only"
              onChange={(event) => {
                const file = event.target.files?.[0];
                // Cleared so that the same file can be chosen again after a failure.
                event.target.value = "";
                if (file) void send(file);
              }}
            />
          </label>
          <button type="button" disabled={!asset.can_remove} onClick={() => onEdit(asset)} className={BUTTON}>
            Edit
          </button>
          <button type="button" disabled={!asset.can_remove} onClick={() => onArchive(asset)} className={BUTTON}>
            Archive
          </button>
        </div>
      </div>
      {!asset.can_remove && (
        <p className="text-sm text-amber-200">
          {isAssigned
            ? "Assigned to a plan that is still in progress, so it cannot be edited or archived."
            : "Your role in this business does not allow editing or archiving assets."}
        </p>
      )}
      {asset.documents.length > 0 && (
        <ul aria-label={`Documents for ${asset.name}`} className="text-sm text-white/60">
          {asset.documents.map((document) => (
            <li key={document.id}>
              {document.filename} ({Math.max(1, Math.round(document.size_bytes / 1024))} KB)
            </li>
          ))}
        </ul>
      )}
      {upload && (
        <p
          role={upload.state === "failed" ? "alert" : "status"}
          className={`text-sm ${upload.state === "failed" ? "text-red-300" : "text-white/70"}`}
        >
          {upload.text}
        </p>
      )}
    </li>
  );
}
