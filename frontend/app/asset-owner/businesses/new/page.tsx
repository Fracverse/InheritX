"use client";

import { Suspense, useState } from "react";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { ArrowLeft } from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import { useWalletResource } from "@/hooks/useWalletResource";
import { getBusiness } from "@/app/lib/api/businesses";
import { BusinessProfileForm } from "@/components/business/BusinessProfileForm";
import { ConnectWalletState, ErrorState, LoadingState } from "@/components/business/StateViews";

const ignoreCreated = () => {};

function EditBusiness({ id }: { id: string }) {
  const { data, error, loading, reload } = useWalletResource(
    `business:${id}`,
    (signer) => getBusiness(signer, id),
    { live: false },
  );
  if (loading) return <LoadingState label="Loading business profile" />;
  if (!data) {
    return (
      <ErrorState
        message={error ?? "Could not load this business profile."}
        onRetry={() => void reload()}
      />
    );
  }
  if (!data.can_edit) {
    return <ErrorState message="Your role lets you view this business profile, but not edit it." />;
  }
  return <BusinessProfileForm business={data} onCreated={ignoreCreated} />;
}

function BusinessEditor() {
  const { address } = useWallet();
  const editId = useSearchParams().get("id");
  const [createdId, setCreatedId] = useState<string | null>(null);
  // Saving a new draft puts its id in the address, so that reloading the page
  // continues it. The form itself must stay as it is.
  const isEditing = editId !== null && editId !== createdId;

  return (
    <>
      <header>
        <p className="text-xs font-semibold uppercase tracking-widest text-[#33C5E0]">
          Business succession
        </p>
        <h1 className="mt-2 text-2xl font-semibold">
          {editId ? "Edit business profile" : "Register a business"}
        </h1>
        <p className="mt-1 text-sm text-slate-400">
          Save a draft and return later, or submit the profile for verification.
        </p>
      </header>
      {!address ? (
        <ConnectWalletState description="Business profiles are saved with your wallet's signature." />
      ) : isEditing ? (
        <EditBusiness key={`${address}:${editId}`} id={editId} />
      ) : (
        <BusinessProfileForm
          key={address}
          business={null}
          onCreated={(id) => {
            setCreatedId(id);
            window.history.replaceState(null, "", `?id=${encodeURIComponent(id)}`);
          }}
        />
      )}
    </>
  );
}

export default function BusinessEditorPage() {
  return (
    <div className="mx-auto max-w-3xl space-y-6 text-white">
      <Link
        href="/asset-owner/business-succession"
        className="inline-flex items-center gap-2 text-sm text-slate-400 hover:text-white"
      >
        <ArrowLeft size={16} aria-hidden="true" /> Business Succession
      </Link>
      <Suspense fallback={<LoadingState label="Loading form" />}>
        <BusinessEditor />
      </Suspense>
    </div>
  );
}
