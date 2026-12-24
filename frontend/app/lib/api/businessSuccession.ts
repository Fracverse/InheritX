import { StrKey } from "@stellar/stellar-sdk";

export type SuccessorConfiguration = {
  name: string;
  email: string;
  wallet: string;
  relationship: string;
  allocation: number;
};

export type BusinessSuccessionConfiguration = {
  businessId: string;
  assets: string[];
  successors: SuccessorConfiguration[];
  condition: string;
  guardianCount: number;
  transaction_hash?: string;
  network?: "testnet" | "public";
};

export type BusinessSuccessionPlan = {
  id: string;
  business_id: string;
  configuration: BusinessSuccessionConfiguration;
  status: "submitted" | "active" | "cancelled" | string;
  created_at: string;
  updated_at: string;
};

export async function signedBusinessRequest<T>(
  address: string,
  signMessage: (message: string) => Promise<string>,
  path: string,
  method: "GET" | "PUT" | "POST" | "DELETE",
  value?: unknown
): Promise<T> {
  const timestamp = Math.floor(Date.now() / 1000);
  const body = value === undefined ? "" : JSON.stringify(value);
  const signature = await signMessage(`${timestamp}.${body}`);
  const response = await fetch(`${process.env.NEXT_PUBLIC_API_URL ?? ""}${path}`, {
    method,
    headers: {
      "Content-Type": "application/json",
      "X-Public-Key": Array.from(StrKey.decodeEd25519PublicKey(address), (byte) =>
        byte.toString(16).padStart(2, "0")
      ).join(""),
      "X-Timestamp": String(timestamp),
      "X-Signature": signature,
    },
    ...(value === undefined ? {} : { body }),
  });
  if (!response.ok) throw new Error(`Request failed (${response.status})`);
  return (response.status === 204 ? null : await response.json()) as T;
}
