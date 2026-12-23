import { generateKeyPairSync, sign, verify } from "node:crypto";
import { StrKey } from "@stellar/stellar-sdk";
import type { BusinessAsset } from "@/app/lib/api/businessAssets";

/**
 * A wallet that returns real base64 signatures, and a check that behaves like
 * the backend: it verifies the exact body and refuses a repeated signature.
 */
export function createTestWallet() {
  // Node's crypto rather than stellar-sdk's Keypair, which rejects jsdom's Uint8Array.
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  const seen = new Set<string>();

  return {
    address: StrKey.encodeEd25519PublicKey(raw),
    signMessage: async (message: string) =>
      sign(null, Buffer.from(message), privateKey).toString("base64"),
    async isAuthentic(request: Request): Promise<boolean> {
      const signature = request.headers.get("x-signature") ?? "";
      if (!/^[0-9a-f]{128}$/.test(signature) || seen.has(signature)) return false;
      seen.add(signature);
      const body = await request.clone().text();
      return (
        request.headers.get("x-public-key") === raw.toString("hex") &&
        verify(
          null,
          Buffer.from(`${request.headers.get("x-timestamp")}.${body}`),
          publicKey,
          Buffer.from(signature, "hex"),
        )
      );
    },
  };
}

export function businessAsset(overrides: Partial<BusinessAsset> = {}): BusinessAsset {
  return {
    id: "asset-1",
    business_id: "business-1",
    business_name: "Acme Ltd",
    registered_by: "GREGISTRANT",
    name: "Founder shares",
    category: "company_shares",
    description: "Class A voting shares",
    declared_legal_owner: null,
    ownership_share_bps: 5050,
    quantity: null,
    identifier: "CERT-001",
    estimated_value: "1250000.50",
    currency: "USD",
    valued_at: null,
    ledger_type: "off_chain",
    network: null,
    contract_address: null,
    verification_status: "unverified",
    verified_at: null,
    transfer_restrictions: [],
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    documents: [],
    plans: [],
    can_remove: true,
    eligible_for_plan: true,
    ineligibility_reason: null,
    ...overrides,
  };
}
