"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { useParams } from "next/navigation";
import { useWallet } from "@/context/WalletContext";
import {
  businessAssetsAPI,
  type BusinessAsset,
  type BusinessAssetInput,
} from "@/app/lib/api/businessAssets";
import { AssetForm } from "@/components/business-succession/AssetForm";
import { AssetList } from "@/components/business-succession/AssetList";

const errorText = (error: unknown, fallback: string) =>
  error instanceof Error && error.message ? error.message : fallback;

export default function BusinessAssetsPage() {
  const { address } = useWallet();
  // Remounts for another wallet, so one wallet's assets are never left showing.
  return <BusinessAssets key={address} />;
}

function BusinessAssets() {
  const { businessId } = useParams<{ businessId: string }>();
  const { address, signMessage } = useWallet();
  const signer = useMemo(
    () => (address ? { address, signMessage } : null),
    [address, signMessage],
  );
  const [assets, setAssets] = useState<BusinessAsset[] | null>(null);
  const [editing, setEditing] = useState<BusinessAsset | null>(null);
  /** Changing the form's key clears it after each registration. */
  const [registered, setRegistered] = useState(0);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  const refresh = useCallback(async () => {
    if (!signer) return;
    try {
      setAssets(await businessAssetsAPI.listBusinessAssets(businessId, signer));
      setError("");
    } catch (e) {
      setError(errorText(e, "Unable to load assets"));
    }
  }, [businessId, signer]);

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- state is set after the request
    void refresh();
  }, [refresh]);

  async function save(input: BusinessAssetInput) {
    if (!signer) throw new Error("Connect a wallet first.");
    if (editing) await businessAssetsAPI.updateBusinessAsset(editing.id, input, signer);
    else await businessAssetsAPI.createBusinessAsset(businessId, input, signer);
    setNotice(editing ? `${input.name} updated.` : `${input.name} registered.`);
    setEditing(null);
    setRegistered((count) => count + 1);
    // The asset is stored, so a failed reload must not look like a failed save.
    void refresh();
  }

  async function archive(asset: BusinessAsset) {
    if (!signer || !window.confirm(`Archive ${asset.name}?`)) return;
    setNotice("");
    try {
      await businessAssetsAPI.removeAsset(asset.id, signer);
      if (editing?.id === asset.id) setEditing(null);
      setNotice(`${asset.name} archived.`);
      await refresh();
    } catch (e) {
      setError(errorText(e, "Unable to archive asset"));
    }
  }

  async function upload(asset: BusinessAsset, file: File) {
    if (!signer) throw new Error("Connect a wallet first.");
    await businessAssetsAPI.uploadDocument(asset.id, file, signer);
    void refresh();
  }

  return (
    <main className="mx-auto max-w-5xl space-y-8 p-6 text-white">
      <header>
        <p className="text-sm text-white/60">Business succession</p>
        <h1 className="text-3xl font-semibold">Register business assets</h1>
        <p className="mt-2 text-white/70">
          Record assets for succession planning. Registration does not establish legal title.
        </p>
      </header>
      {!signer && <p role="status">Connect a wallet to manage business assets.</p>}
      {error && (
        <div role="alert" className="rounded-lg border border-red-500/40 p-3 text-red-200">
          {error}{" "}
          <button type="button" onClick={() => void refresh()} className="underline">
            Reload assets
          </button>
        </div>
      )}
      {notice && <p role="status">{notice}</p>}
      <AssetForm
        key={editing?.id ?? `new-${registered}`}
        asset={editing ?? undefined}
        disabled={!signer}
        onSubmit={save}
        onCancel={editing ? () => setEditing(null) : undefined}
      />
      {signer && (
        <section aria-labelledby="asset-list-heading">
          <h2 id="asset-list-heading" className="mb-3 text-xl font-semibold">
            Registered assets
          </h2>
          {assets === null ? (
            !error && <p className="text-white/60">Loading assets…</p>
          ) : assets.length === 0 ? (
            <p className="text-white/60">No assets registered yet.</p>
          ) : (
            <AssetList
              assets={assets}
              onEdit={(asset) => {
                setNotice("");
                setEditing(asset);
                window.scrollTo({ top: 0, behavior: "smooth" });
              }}
              onArchive={(asset) => void archive(asset)}
              onUpload={upload}
            />
          )}
        </section>
      )}
    </main>
  );
}
