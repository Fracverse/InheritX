"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { useWallet } from "@/context/WalletContext";
import { onBusinessChange } from "@/app/lib/api/businesses";
import type { WalletSigner } from "@/app/lib/api/walletRequest";

interface Result<T> {
  /** Wallet and resource the result belongs to. */
  key: string;
  data: T | null;
  error: string | null;
}

/**
 * Loads data that belongs to the connected wallet, and reloads it when business
 * data changes. A result is only exposed for the wallet and `resource` it was
 * loaded for, so switching wallets never shows the previous wallet's data.
 */
export function useWalletResource<T>(
  resource: string,
  load: (signer: WalletSigner) => Promise<T>,
  /** Off for forms, which must not reload under the user or after their own save. */
  { live = true }: { live?: boolean } = {},
) {
  const { address, kit, signMessage } = useWallet();
  const [result, setResult] = useState<Result<T> | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const latestRequest = useRef(0);
  const current = useRef({ load, signMessage });
  useEffect(() => {
    current.current = { load, signMessage };
  });

  // The wallet kit is created after the first render; nothing can be signed before.
  const ready = Boolean(address && kit);
  const key = `${address}:${resource}`;

  const reload = useCallback(async () => {
    if (!address || !ready) return;
    const request = ++latestRequest.current;
    setRefreshing(true);
    let next: Pick<Result<T>, "data" | "error">;
    try {
      const signer = { address, signMessage: current.current.signMessage };
      next = { data: await current.current.load(signer), error: null };
    } catch (error) {
      next = {
        data: null,
        error: error instanceof Error && error.message ? error.message : "Something went wrong.",
      };
    }
    if (request !== latestRequest.current) return;
    setRefreshing(false);
    // A failed refresh keeps what is already on screen.
    setResult((previous) => ({
      key,
      error: next.error,
      data: next.data ?? (previous?.key === key ? previous.data : null),
    }));
  }, [address, ready, key]);

  useEffect(() => {
    void reload();
    const unsubscribe = live ? onBusinessChange(() => void reload()) : undefined;
    return () => {
      unsubscribe?.();
      latestRequest.current += 1;
    };
  }, [reload, live]);

  const own = result?.key === key ? result : null;
  return {
    isConnected: Boolean(address),
    data: own?.data ?? null,
    error: own?.error ?? null,
    /** Nothing to show yet. */
    loading: Boolean(address) && !own,
    refreshing,
    reload,
  };
}
