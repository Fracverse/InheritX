"use client";

import { useCallback, useEffect, useState } from "react";
import { StrKey } from "@stellar/stellar-sdk";
import { useWallet } from "@/context/WalletContext";

type Invitation = {
  id: string;
  status: "pending" | "accepted" | "declined" | "expired" | "revoked";
  expires_at: string;
  responded_at?: string | null;
  created_at?: string;
  business: string;
  owner_wallet: string;
  successor_name?: string;
  successor_email?: string;
  allocation_bps?: number;
  condition?: string | null;
  assets: Array<{ id: string; name: string; category: string }>;
};

const publicKeyHex = (address: string) =>
  Array.from(StrKey.decodeEd25519PublicKey(address), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");

function statusLabel(invitation: Invitation) {
  if (
    invitation.status === "pending" &&
    new Date(invitation.expires_at).getTime() <= Date.now()
  )
    return "expired";
  return invitation.status;
}

export default function SuccessorInvitationsPage() {
  const { address, signMessage } = useWallet();
  const [token] = useState(() =>
    typeof window === "undefined"
      ? ""
      : (new URLSearchParams(window.location.hash.slice(1)).get("token") ?? ""),
  );
  const [invitations, setInvitations] = useState<Invitation[]>([]);
  const [detail, setDetail] = useState<Invitation | null>(null);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);

  const signedRequest = useCallback(
    async (path: string, method: string, body?: unknown) => {
      if (!address)
        throw new Error("Connect your Stellar wallet to review an invitation.");
      const timestamp = Math.floor(Date.now() / 1000);
      const serialized = body === undefined ? "" : JSON.stringify(body);
      const signature = await signMessage(`${timestamp}.${serialized}`);
      const response = await fetch(
        `${process.env.NEXT_PUBLIC_API_URL ?? ""}${path}`,
        {
          method,
          headers: {
            "Content-Type": "application/json",
            "X-Public-Key": publicKeyHex(address),
            "X-Timestamp": String(timestamp),
            "X-Signature": signature,
          },
          ...(body === undefined ? {} : { body: serialized }),
        },
      );
      const result = await response.json().catch(() => null);
      if (!response.ok)
        throw new Error(
          result?.error ?? `Invitation request failed (${response.status}).`,
        );
      return result;
    },
    [address, signMessage],
  );

  useEffect(() => {
    if (!address) return;
    let live = true;
    void signedRequest("/api/succession-invitations", "GET")
      .then((result: Invitation[]) => {
        if (live) setInvitations(Array.isArray(result) ? result : []);
      })
      .catch((error: unknown) => {
        if (live)
          setMessage(
            error instanceof Error
              ? error.message
              : "Could not load invitations.",
          );
      });
    return () => {
      live = false;
    };
  }, [address, signedRequest]);

  useEffect(() => {
    if (!address || !token) return;
    let live = true;
    void signedRequest(
      `/api/succession-invitations/${encodeURIComponent(token)}`,
      "GET",
    )
      .then((result: Invitation) => {
        if (live) setDetail(result);
      })
      .catch((error: unknown) => {
        if (live)
          setMessage(
            error instanceof Error
              ? error.message
              : "Could not load this invitation.",
          );
      });
    return () => {
      live = false;
    };
  }, [address, signedRequest, token]);

  async function respond(action: "accept" | "decline") {
    if (!token) return;
    setBusy(true);
    setMessage("");
    try {
      const result = await signedRequest(
        "/api/succession-invitations/respond",
        "POST",
        { token, action },
      );
      if (detail) setDetail({ ...detail, status: result.status });
      setMessage(
        action === "accept"
          ? "Your acceptance was recorded. This does not transfer asset ownership."
          : "Your decline was recorded.",
      );
      const updated = await signedRequest("/api/succession-invitations", "GET");
      setInvitations(Array.isArray(updated) ? updated : []);
    } catch (error) {
      setMessage(
        error instanceof Error
          ? error.message
          : "Could not submit your response.",
      );
    } finally {
      setBusy(false);
    }
  }

  const cards = detail ? [detail] : invitations;
  return (
    <main className="mx-auto max-w-3xl space-y-6 p-6 text-slate-100">
      <header>
        <p className="text-sm text-primary">Business succession</p>
        <h1 className="text-3xl font-semibold">Successor invitations</h1>
        <p className="mt-2 text-slate-300">
          Review the business and assets before responding. An acceptance
          records your decision; it does not transfer assets.
        </p>
      </header>
      {!address && (
        <p role="status">
          Connect a Stellar wallet to securely load the invitations addressed to
          you.
        </p>
      )}
      {address && !token && invitations.length === 0 && (
        <p role="status">
          No active wallet-linked invitations were found. For an email
          invitation, open its secure review link.
        </p>
      )}
      {cards.map((invitation) => {
        const status = statusLabel(invitation);
        return (
          <section
            key={invitation.id}
            className="space-y-4 rounded-xl border border-white/10 bg-white/[0.03] p-5"
          >
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div>
                <h2 className="text-xl font-medium">{invitation.business}</h2>
                <p className="text-sm text-slate-300">
                  Invited by owner wallet {invitation.owner_wallet}
                </p>
                {invitation.successor_name && (
                  <p className="text-sm text-slate-400">
                    For {invitation.successor_name}
                    {invitation.allocation_bps
                      ? ` · ${invitation.allocation_bps / 100}% allocation`
                      : ""}
                  </p>
                )}
              </div>
              <span className="rounded-full border border-white/15 px-3 py-1 text-sm capitalize">
                {status}
              </span>
            </div>
            <p className="text-sm">
              Expires {new Date(invitation.expires_at).toLocaleString()}
            </p>
            <div>
              <h3 className="font-medium">Assigned assets</h3>
              {invitation.assets.length ? (
                <ul className="mt-2 space-y-1">
                  {invitation.assets.map((asset) => (
                    <li
                      key={asset.id}
                      className="rounded border border-white/10 p-2"
                    >
                      {asset.name}{" "}
                      <span className="text-xs text-slate-400">
                        {asset.category}
                      </span>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="mt-2 text-sm text-slate-400">
                  No asset details were attached to this invitation.
                </p>
              )}
            </div>
            {invitation.condition && (
              <p className="text-sm">
                Succession condition: {invitation.condition}
              </p>
            )}
            {token && status === "pending" && (
              <div className="flex gap-3">
                <button
                  disabled={busy}
                  onClick={() => void respond("accept")}
                  className="rounded bg-primary px-4 py-2 font-medium text-slate-950 disabled:opacity-50"
                >
                  {busy ? "Saving…" : "Accept invitation"}
                </button>
                <button
                  disabled={busy}
                  onClick={() => void respond("decline")}
                  className="rounded border border-white/20 px-4 py-2 disabled:opacity-50"
                >
                  Decline
                </button>
              </div>
            )}
          </section>
        );
      })}
      {message && (
        <p role="status" className="rounded border border-white/10 p-3">
          {message}
        </p>
      )}
    </main>
  );
}
