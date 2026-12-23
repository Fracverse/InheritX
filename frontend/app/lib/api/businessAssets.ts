/**
 * Business Assets API Client
 *
 * Every request is signed by the caller's wallet; the backend checks that wallet's
 * role in the business holding the asset.
 */
import { ApiError, apiClient, type ApiClient, type ApiResponse } from "./client";
import { walletHeaders, type WalletSigner } from "./walletSignature";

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
  kind: "inheritance" | "business_succession";
  /** Only inheritance plans hold a token. */
  token_address: string | null;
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
  /** Units held, as a decimal string, when the asset is not held as a share. */
  quantity: string | null;
  /** Serial number, share certificate, title deed or similar reference. */
  identifier: string;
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
  /** Decided by the backend, which checks it again when a plan is submitted. */
  eligible_for_plan: boolean;
  ineligibility_reason: string | null;
}

export type BusinessAssetInput = Pick<
  BusinessAsset,
  | "name"
  | "category"
  | "description"
  | "declared_legal_owner"
  | "ownership_share_bps"
  | "quantity"
  | "identifier"
  | "estimated_value"
  | "currency"
  | "ledger_type"
  | "network"
  | "contract_address"
  | "transfer_restrictions"
>;

export type AssetSigner = WalletSigner;

export class BusinessAssetsAPI {
  constructor(private client: ApiClient = apiClient) {}

  /** `body` must be the object passed to the client, which serialises it the same way. */
  private async signedConfig(signer: AssetSigner, body?: unknown) {
    const text = body === undefined ? "" : JSON.stringify(body);
    // Signatures are single-use, so a retry would always be rejected as a replay.
    return { headers: await walletHeaders(signer, text), retry: false as const };
  }

  async listBusinessAssets(businessId: string, signer: AssetSigner): Promise<BusinessAsset[]> {
    const response = await this.client.get<ApiResponse<BusinessAsset[]>>(
      `/api/businesses/${encodeURIComponent(businessId)}/assets`, await this.signedConfig(signer),
    );
    if (!response.data) throw new ApiError("The server returned no asset list.");
    return response.data;
  }

  async createBusinessAsset(businessId: string, input: BusinessAssetInput, signer: AssetSigner): Promise<BusinessAsset> {
    const response = await this.client.post<ApiResponse<BusinessAsset>>(
      `/api/businesses/${encodeURIComponent(businessId)}/assets`, input, await this.signedConfig(signer, input),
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

  async updateBusinessAsset(assetId: string, input: BusinessAssetInput, signer: AssetSigner): Promise<BusinessAsset> {
    const response = await this.client.put<ApiResponse<BusinessAsset>>(
      `/api/business-assets/${encodeURIComponent(assetId)}`, input, await this.signedConfig(signer, input),
    );
    if (!response.data) throw new ApiError("The server returned no asset data.");
    return response.data;
  }

  async uploadDocument(assetId: string, file: File, signer: AssetSigner): Promise<BusinessAssetDocument> {
    if (file.size === 0 || file.size > 10 * 1024 * 1024) throw new Error("Choose a document up to 10 MB.");
    if (!["application/pdf", "image/jpeg", "image/png"].includes(file.type)) throw new Error("Upload a PDF, JPEG, or PNG document.");
    const bytes = new Uint8Array(await file.arrayBuffer());
    let binary = ""; for (const byte of bytes) binary += String.fromCharCode(byte);
    const body = { document_type: "supporting_evidence", filename: file.name, content_type: file.type, content_base64: btoa(binary) };
    const response = await this.client.post<ApiResponse<BusinessAssetDocument>>(
      `/api/business-assets/${encodeURIComponent(assetId)}/documents`,
      body,
      { ...(await this.signedConfig(signer, body)), timeout: 60_000 },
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
