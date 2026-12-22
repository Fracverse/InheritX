"use client";

import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { StrKey } from "@stellar/stellar-sdk";
import { ArrowLeft } from "lucide-react";
import { PlanDocumentsAPI } from "@/app/lib/api/planDocuments";
import { DocumentCentre } from "@/components/documents/DocumentCentre";
import { useWallet } from "@/context/WalletContext";
import { getPlan } from "@/lib/api/dataSource";

const subscribeToStorage = (onChange: () => void) => {
  window.addEventListener("storage", onChange);
  return () => window.removeEventListener("storage", onChange);
};

export default function PlanDocumentsPage() {
  const planId = useParams().planId as string;
  const { address, signMessage, openModal } = useWallet();
  const [beneficiaries, setBeneficiaries] = useState<string[]>([]);

  // Server-rendered as signed out, so hydration matches.
  const token = useSyncExternalStore(
    subscribeToStorage,
    () => localStorage.getItem("auth_token"),
    () => null,
  );

  const api = useMemo(() => {
    if (address)
      return new PlanDocumentsAPI({ type: "wallet", address, signMessage });
    return token ? new PlanDocumentsAPI({ type: "token", token }) : null;
  }, [address, signMessage, token]);

  useEffect(() => {
    let cancelled = false;
    getPlan(planId)
      .then((plan) => {
        if (cancelled) return;
        const wallets = (plan?.beneficiaries ?? [])
          .map((item) => item.wallet_address as string)
          .filter((wallet) => StrKey.isValidEd25519PublicKey(wallet));
        setBeneficiaries([...new Set(wallets)]);
      })
      // Only the sharing suggestions depend on this; documents still work.
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [planId]);

  return (
    <div className="max-w-4xl space-y-5">
      <div className="flex items-center gap-3">
        <Link
          href={`/asset-owner/plans/${encodeURIComponent(planId)}`}
          aria-label="Back to plan"
          className="rounded-xl border border-white/10 p-2 text-slate-400 hover:bg-white/5 hover:text-white"
        >
          <ArrowLeft size={15} />
        </Link>
        <div>
          <h1 className="text-xl font-semibold text-white">Document centre</h1>
          <p className="mt-0.5 text-xs text-slate-500">
            Documents supporting this succession plan
          </p>
        </div>
      </div>
      {api ? (
        // Remount on wallet or plan change so one account's list never shows
        // for another.
        <DocumentCentre
          key={`${planId}:${address ?? token}`}
          api={api}
          planId={planId}
          shareOptions={beneficiaries}
        />
      ) : (
        <div className="space-y-4 rounded-2xl border border-white/[0.08] bg-white/[0.03] px-5 py-12 text-center">
          <p className="text-sm text-slate-400">
            Connect your wallet to view this plan&apos;s documents.
          </p>
          <button
            type="button"
            onClick={openModal}
            className="rounded-xl bg-[#33C5E0] px-4 py-2 text-sm font-medium text-black"
          >
            Connect wallet
          </button>
        </div>
      )}
    </div>
  );
}
