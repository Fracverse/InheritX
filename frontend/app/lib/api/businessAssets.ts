/**
 * Business Assets API Client
 *
 * Every request is signed by the caller's wallet; the backend checks that wallet's
 * role in the business holding the asset.
 */
import { StrKey } from "@stellar/stellar-sdk";
import { ApiError, apiClient, type ApiClient, type ApiResponse } from "./client";

export type LedgerType = "on_chain" | "off_chain";
export type AssetVerificationStatus = "unverified" | "pending" | "verified" | "rejected";

export interface BusinessAssetDocument {
  id: string;
  document_type: string;
  filename: string;
  content_type: string;
  size_bytes: number;
  uploaded_at: string;
}

export interface AssociatedPlan {
  id: string;
  token_address: string;
  status: string;
  assigned_at: string;
  blocks_removal: boolean;
}

export interface BusinessAsset {
  id: string;
  business_id: string;
  business_name: string;
  /** Wallet that registered the asset; not a statement of legal ownership. */
  registered_by: string;
  name: string;
  category: string;
  description: string;
  declared_legal_owner: string | null;
  ownership_share_bps: number | null;
  /** Decimal string; kept as text so large values are not rounded. */
  estimated_value: string | null;
  currency: string | null;
  valued_at: string | null;
  ledger_type: LedgerType;
  network: string | null;
  contract_address: string | null;
  verification_status: AssetVerificationStatus;
  verified_at: string | null;
  transfer_restrictions: string[];
  created_at: string;
  updated_at: string;
  documents: BusinessAssetDocument[];
  plans: AssociatedPlan[];
  can_remove: boolean;
}

export interface AssetSigner {
  address: string;
  signMessage: (message: string) => Promise<string>;
}

const toHex = (bytes: Uint8Array) =>
  Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

function signatureToHex(signature: string): string {
  if (/^[0-9a-f]{128}$/i.test(signature)) return signature;
  return toHex(Uint8Array.from(atob(signature), (character) => character.charCodeAt(0)));
}

/** Headers proving control of the wallet for a request without a body. */
async function walletHeaders(signer: AssetSigner): Promise<Record<string, string>> {
  if (!StrKey.isValidEd25519PublicKey(signer.address)) {
    throw new Error("The connected wallet address is not a valid Stellar account.");
  }
  const timestamp = Math.floor(Date.now() / 1000);
  // Matches the backend's canonical "{timestamp}.{body}" payload.
  const signature = await signer.signMessage(`${timestamp}.`);
  return {
    "X-Public-Key": toHex(StrKey.decodeEd25519PublicKey(signer.address)),
    "X-Timestamp": String(timestamp),
    "X-Signature": signatureToHex(signature),
  };
}

export class BusinessAssetsAPI {
  constructor(private client: ApiClient = apiClient) {}

  private async signedConfig(signer: AssetSigner) {
    // Signatures are single-use, so a retry would always be rejected as a replay.
    return { headers: await walletHeaders(signer), retry: false as const };
  }

  async listBusinessAssets(businessId: string, signer: AssetSigner): Promise<BusinessAsset[]> {
    const response = await this.client.get<ApiResponse<BusinessAsset[]>>(
      `/api/businesses/${encodeURIComponent(businessId)}/assets`, await this.signedConfig(signer),
    );
    if (!response.data) throw new ApiError("The server returned no asset list.");
    return response.data;
  }

  async createBusinessAsset(businessId: string, input: Omit<BusinessAsset, "id" | "business_id" | "business_name" | "registered_by" | "verification_status" | "verified_at" | "valued_at" | "created_at" | "updated_at" | "documents" | "plans" | "can_remove">, signer: AssetSigner): Promise<BusinessAsset> {
    const response = await this.client.post<ApiResponse<BusinessAsset>>(
      `/api/businesses/${encodeURIComponent(businessId)}/assets`, input, await this.signedConfig(signer),
    );
    if (!response.data) throw new ApiError("The server returned no asset data.");
    return response.data;
  }

  async getAsset(assetId: string, signer: AssetSigner): Promise<BusinessAsset> {
    const response = await this.client.get<ApiResponse<BusinessAsset>>(
      `/api/business-assets/${encodeURIComponent(assetId)}`,
      await this.signedConfig(signer),
    );
    if (!response.data) throw new ApiError("The server returned no asset data.");
    return response.data;
  }

  async removeAsset(assetId: string, signer: AssetSigner): Promise<void> {
    await this.client.delete(
      `/api/business-assets/${encodeURIComponent(assetId)}`,
      await this.signedConfig(signer),
    );
  }

  async updateBusinessAsset(assetId: string, input: Parameters<BusinessAssetsAPI["createBusinessAsset"]>[1], signer: AssetSigner): Promise<BusinessAsset> {
    const response = await this.client.put<ApiResponse<BusinessAsset>>(
      `/api/business-assets/${encodeURIComponent(assetId)}`, input, await this.signedConfig(signer),
    );
    if (!response.data) throw new ApiError("The server returned no asset data.");
    return response.data;
  }

  async uploadDocument(assetId: string, file: File, signer: AssetSigner): Promise<BusinessAssetDocument> {
    if (file.size === 0 || file.size > 10 * 1024 * 1024) throw new Error("Choose a document up to 10 MB.");
    if (!["application/pdf", "image/jpeg", "image/png"].includes(file.type)) throw new Error("Upload a PDF, JPEG, or PNG document.");
    const bytes = new Uint8Array(await file.arrayBuffer());
    let binary = ""; for (const byte of bytes) binary += String.fromCharCode(byte);
    const response = await this.client.post<ApiResponse<BusinessAssetDocument>>(
      `/api/business-assets/${encodeURIComponent(assetId)}/documents`,
      { document_type: "supporting_evidence", filename: file.name, content_type: file.type, content_base64: btoa(binary) },
      await this.signedConfig(signer),
    );
    if (!response.data) throw new ApiError("The server returned no document data.");
    return response.data;
  }

  async downloadDocument(
    assetId: string,
    documentId: string,
    signer: AssetSigner,
  ): Promise<Blob> {
    const response = await fetch(
      `${this.client.getBaseUrl()}/api/business-assets/${encodeURIComponent(assetId)}` +
        `/documents/${encodeURIComponent(documentId)}/download`,
      { headers: await walletHeaders(signer) },
    );
    if (!response.ok) {
      const body = await response.json().catch(() => ({}));
      throw new ApiError(
        body.error || `Download failed with status ${response.status}`,
        response.status,
      );
    }
    return response.blob();
  }
}

export const businessAssetsAPI = new BusinessAssetsAPI();
