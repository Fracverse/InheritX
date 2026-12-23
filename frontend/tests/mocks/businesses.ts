import { generateKeyPairSync, sign, verify } from "node:crypto";
import { StrKey } from "@stellar/stellar-sdk";
import type {
  BusinessDashboard,
  BusinessPlan,
  BusinessProfile,
} from "@/app/lib/api/businesses";

/** Node's crypto rather than stellar-sdk's Keypair, which rejects jsdom's Uint8Array. */
export function createTestWallet() {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  return {
    address: StrKey.encodeEd25519PublicKey(raw),
    signMessage: async (message: string) =>
      sign(null, Buffer.from(message), privateKey).toString("base64"),
    /** Checks a request the way the backend's signature middleware does. */
    signed: (headers: Headers, body = "") =>
      headers.get("X-Public-Key") === raw.toString("hex") &&
      verify(
        null,
        Buffer.from(`${headers.get("X-Timestamp")}.${body}`),
        publicKey,
        Buffer.from(headers.get("X-Signature") ?? "", "hex"),
      ),
  };
}

export const plan = (overrides: Partial<BusinessPlan> = {}): BusinessPlan => ({
  id: "plan-1",
  business_id: "business-1",
  business_name: "Northwind Foods",
  kind: "succession",
  status: "submitted",
  stage: "pending",
  successors: [
    {
      name: "Ada Obi",
      email: "ada@example.com",
      wallet_address: "",
      relationship: "Daughter",
      allocation_percent: 100,
    },
  ],
  asset_ids: ["asset-1"],
  condition: "owner_death",
  guardian_count: 2,
  created_at: "2026-02-01T12:00:00Z",
  updated_at: "2026-02-03T12:00:00Z",
  ...overrides,
});

export const business = (overrides: Partial<BusinessProfile> = {}): BusinessProfile => ({
  id: "business-1",
  name: "Northwind Foods",
  description: "Family food business",
  industry: "Food production",
  registration_number: "NF-100",
  country: "NG",
  address: "1 Marina Road, Lagos",
  website: "https://northwind.example",
  logo_url: "",
  logo_document_id: null,
  status: "pending",
  created_at: "2026-01-05T12:00:00Z",
  updated_at: "2026-02-10T12:00:00Z",
  your_role: "owner",
  can_edit: true,
  owner_name: "Olive Obi",
  documents: [
    {
      id: "document-1",
      filename: "certificate.pdf",
      content_type: "application/pdf",
      size_bytes: 2048,
      uploaded_at: "2026-01-06T12:00:00Z",
    },
  ],
  plans: [plan()],
  ...overrides,
});

export const dashboard = (overrides: Partial<BusinessDashboard> = {}): BusinessDashboard => ({
  metrics: {
    businesses: 2,
    plans: { total: 21, draft: 3, pending: 4, active: 5, completed: 6, cancelled: 7 },
    successors: 8,
    assets: 9,
    selected_assets: 1,
  },
  businesses: [
    {
      id: "business-1",
      name: "Northwind Foods",
      industry: "Food production",
      status: "draft",
      logo_url: "",
      logo_document_id: null,
      your_role: "owner",
      asset_count: 9,
      updated_at: "2026-02-10T12:00:00Z",
    },
  ],
  plans: [plan()],
  pending_actions: [
    {
      kind: "complete_profile",
      business_id: "business-1",
      business_name: "Northwind Foods",
      plan_id: null,
    },
  ],
  recent_activity: [
    {
      action: "asset_registered",
      business_id: "business-1",
      business_name: "Northwind Foods",
      subject: "Delivery van",
      occurred_at: "2026-02-10T12:00:00Z",
    },
  ],
  ...overrides,
});
