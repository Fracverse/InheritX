/**
 * Business profiles and the Business Succession dashboard.
 *
 * Every request is signed by the caller's wallet; the backend only returns
 * businesses that wallet is an active collaborator of.
 */
import { ApiError } from "./client";
import {
  API_BASE_URL,
  responseError,
  walletFetch,
  walletHeaders,
  type WalletSigner,
} from "./walletRequest";

export type BusinessRole = "owner" | "admin" | "editor" | "viewer";
export type PlanStage = "draft" | "pending" | "active" | "completed" | "cancelled";

export interface PlanSuccessor {
  name: string;
  email: string;
  wallet_address: string;
  relationship: string;
  allocation_percent: number | null;
}

export interface BusinessPlan {
  id: string;
  business_id: string;
  business_name: string;
  /** `inheritance` is an inheritance plan linked to the business profile. */
  kind: "succession" | "inheritance";
  status: string;
  stage: PlanStage;
  successors: PlanSuccessor[];
  asset_ids: string[];
  condition: string | null;
  guardian_count: number | null;
  created_at: string;
  updated_at: string;
}

export interface BusinessDocument {
  id: string;
  filename: string;
  content_type: string;
  size_bytes: number;
  uploaded_at: string;
}

export interface BusinessLogoSource {
  logo_url: string;
  logo_document_id: string | null;
}

export interface BusinessProfile extends BusinessLogoSource {
  id: string;
  name: string;
  description: string;
  industry: string;
  registration_number: string;
  country: string;
  address: string;
  website: string;
  status: string;
  created_at: string;
  updated_at: string;
  your_role: BusinessRole;
  can_edit: boolean;
  owner_name: string;
  documents: BusinessDocument[];
  plans: BusinessPlan[];
}

export interface BusinessSummary extends BusinessLogoSource {
  id: string;
  name: string;
  industry: string;
  status: string;
  your_role: BusinessRole;
  asset_count: number;
  updated_at: string;
}

export interface PendingAction {
  kind:
    | "complete_profile"
    | "correct_profile"
    | "finish_plan_draft"
    | "plan_awaiting_review"
    | "plan_triggered";
  business_id: string;
  business_name: string;
  plan_id: string | null;
}

export interface BusinessActivity {
  action: string;
  business_id: string;
  business_name: string;
  subject: string | null;
  occurred_at: string;
}

export interface BusinessDashboard {
  metrics: {
    businesses: number;
    plans: Record<PlanStage | "total", number>;
    successors: number;
    assets: number;
    selected_assets: number;
  };
  businesses: BusinessSummary[];
  plans: BusinessPlan[];
  pending_actions: PendingAction[];
  recent_activity: BusinessActivity[];
}

export interface SaveBusinessRequest {
  name: string;
  owner_name: string;
  description: string;
  industry: string;
  registration_number: string;
  country: string;
  address: string;
  website: string;
  logo_url: string;
  logo_document_id: string | null;
  registration_documents: string[];
  plan_ids: string[];
  status: "draft" | "pending";
}

const businessPath = (id: string) => `/api/businesses/${encodeURIComponent(id)}`;

export async function getBusinessDashboard(signer: WalletSigner): Promise<BusinessDashboard> {
  return (await walletFetch(signer, "GET", "/api/business-succession/dashboard")).json();
}

export async function getBusiness(signer: WalletSigner, id: string): Promise<BusinessProfile> {
  // Served by the overview read model, distinct from the business-succession
  // CRUD endpoint at the same base path.
  return (await walletFetch(signer, "GET", `${businessPath(id)}/overview`)).json();
}

/** Creates a profile, or updates the one with `id`. Returns its id. */
export async function saveBusiness(
  signer: WalletSigner,
  profile: SaveBusinessRequest,
  id?: string | null,
): Promise<string> {
  const response = id
    ? await walletFetch(signer, "PUT", businessPath(id), profile)
    : await walletFetch(signer, "POST", "/api/businesses", profile);
  const state: { businesses?: { id: string }[] } = await response.json();
  // Businesses are listed oldest first.
  const savedId = id ?? state.businesses?.at(-1)?.id;
  if (!savedId) {
    throw new Error("The profile was saved, but the server did not return its identifier.");
  }
  notifyBusinessChange();
  return savedId;
}

// ── Documents ─────────────────────────────────────────────────────────────────

export type BusinessDocumentKind = "registration" | "logo";

/** Mirrors MAX_KYC_UPLOAD_BYTES in backend/src/kyc_documents.rs. */
export const MAX_BUSINESS_DOCUMENT_BYTES = 10 * 1024 * 1024;
export const MAX_REGISTRATION_DOCUMENTS = 10;

const DOCUMENT_TYPES: Record<BusinessDocumentKind, string[]> = {
  registration: ["application/pdf", "image/png", "image/jpeg"],
  logo: ["image/png", "image/jpeg"],
};

export const businessDocumentAccept = (kind: BusinessDocumentKind) =>
  DOCUMENT_TYPES[kind].join(",");

/** Early feedback only; the backend checks the actual contents. */
export function validateBusinessDocument(kind: BusinessDocumentKind, file: File): string | null {
  if (!DOCUMENT_TYPES[kind].includes(file.type)) {
    return kind === "logo"
      ? "Choose a PNG or JPEG image."
      : "Choose a PDF, PNG or JPEG file.";
  }
  if (file.size === 0) return "This file is empty.";
  if (file.size > MAX_BUSINESS_DOCUMENT_BYTES) return "Files can be at most 10 MiB.";
  return null;
}

function readBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("This file could not be read."));
    reader.onload = () => {
      const url = String(reader.result);
      resolve(url.slice(url.indexOf(",") + 1));
    };
    reader.readAsDataURL(file);
  });
}

/**
 * Uploads a file and resolves to its document id. Uses XMLHttpRequest because
 * `fetch` cannot report upload progress.
 */
export async function uploadBusinessDocument(
  signer: WalletSigner,
  kind: BusinessDocumentKind,
  file: File,
  onProgress?: (percent: number) => void,
): Promise<string> {
  const problem = validateBusinessDocument(kind, file);
  if (problem) throw new Error(problem);
  const body = JSON.stringify({
    kind,
    filename: file.name,
    content_type: file.type,
    content_base64: await readBase64(file),
  });
  const headers = await walletHeaders(signer, body);

  return new Promise((resolve, reject) => {
    const request = new XMLHttpRequest();
    request.open("POST", `${API_BASE_URL}/api/business-documents/upload`);
    request.timeout = 120_000;
    request.setRequestHeader("Content-Type", "application/json");
    for (const [name, value] of Object.entries(headers)) request.setRequestHeader(name, value);
    request.upload.onprogress = (event) => {
      if (event.lengthComputable && event.total > 0) {
        onProgress?.(Math.round((event.loaded / event.total) * 100));
      }
    };
    request.onerror = () =>
      reject(new ApiError("Could not reach the server. Please try again."));
    request.ontimeout = () => reject(new ApiError("The upload timed out.", 408));
    request.onload = () => {
      let data: { document_id?: string } | null = null;
      try {
        data = JSON.parse(request.responseText);
      } catch {
        // Handled below: there is no document id.
      }
      if (request.status < 200 || request.status >= 300) {
        reject(responseError(request.status, data));
      } else if (!data?.document_id) {
        reject(new ApiError("The server did not confirm the upload."));
      } else {
        resolve(data.document_id);
      }
    };
    request.send(body);
  });
}

const documentPath = (id: string) => `/api/kyc/documents/${encodeURIComponent(id)}`;

/** Opens a private registration document in a new tab. */
export async function openBusinessDocument(signer: WalletSigner, id: string): Promise<void> {
  // Opened before the request, or the browser would block it as a popup.
  const preview = window.open("about:blank", "_blank");
  if (!preview) throw new Error("Allow popups to open this document.");
  try {
    const response = await walletFetch(signer, "GET", documentPath(id));
    const url = URL.createObjectURL(await response.blob());
    preview.location.href = url;
    // Long enough for the new tab to have read it.
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  } catch (error) {
    preview.close();
    throw error;
  }
}

/** Address of the logo image, or null when the business has none. */
export function businessLogoUrl(business: BusinessLogoSource): string | null {
  if (business.logo_document_id) return `${API_BASE_URL}${documentPath(business.logo_document_id)}`;
  return /^https?:\/\//i.test(business.logo_url) ? business.logo_url : null;
}

// ── Change notification ───────────────────────────────────────────────────────

const CHANGE_KEY = "inheritx:business-change";

/** Tells open business pages, in this tab and others, to load fresh data. */
export function notifyBusinessChange(): void {
  window.dispatchEvent(new Event(CHANGE_KEY));
  try {
    localStorage.setItem(CHANGE_KEY, String(Date.now()));
  } catch {
    // Storage can be unavailable; other tabs then refresh on their next visit.
  }
}

export function onBusinessChange(listener: () => void): () => void {
  const onStorage = (event: StorageEvent) => {
    if (event.key === CHANGE_KEY) listener();
  };
  window.addEventListener(CHANGE_KEY, listener);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(CHANGE_KEY, listener);
    window.removeEventListener("storage", onStorage);
  };
}
