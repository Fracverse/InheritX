/** Business ownership verification (reviewer side, admin JWT). */
import type {
  BusinessVerification,
  VerificationDocumentType,
  VerificationStatus,
} from "./businessVerification";
import { ApiError, apiClient } from "./client";

export interface VerificationQueueItem {
  business_id: string;
  business_name: string;
  status: VerificationStatus;
  submitted_at: string | null;
  reviewed_at: string | null;
}

export interface VerificationDecision {
  decision: "approve" | "reject" | "request_documents";
  feedback: string;
  requested_documents: VerificationDocumentType[];
}

const BASE = "/api/admin/business-verifications";
const itemPath = (businessId: string, suffix = "") =>
  `${BASE}/${encodeURIComponent(businessId)}${suffix}`;

export async function listVerifications(
  status: VerificationStatus,
): Promise<VerificationQueueItem[]> {
  const result = await apiClient.get<{ data: VerificationQueueItem[] }>(
    `${BASE}?status=${status}`,
  );
  return result.data;
}

export async function getVerificationForReview(
  businessId: string,
): Promise<BusinessVerification> {
  const result = await apiClient.get<{ data: BusinessVerification }>(
    itemPath(businessId),
  );
  return result.data;
}

export async function reviewVerification(
  businessId: string,
  decision: VerificationDecision,
): Promise<BusinessVerification> {
  // Not retried: a decision that did go through would come back as a conflict.
  const result = await apiClient.post<{ data: BusinessVerification }>(
    itemPath(businessId, "/review"),
    decision,
    { retry: false },
  );
  return result.data;
}

export async function downloadEvidence(
  businessId: string,
  documentId: string,
): Promise<Blob> {
  const token = localStorage.getItem("auth_token");
  const response = await fetch(
    `${apiClient.getBaseUrl()}${itemPath(businessId, `/documents/${encodeURIComponent(documentId)}/download`)}`,
    { headers: token ? { Authorization: `Bearer ${token}` } : {} },
  );
  if (!response.ok)
    throw new ApiError(`Request failed (${response.status})`, response.status);
  return response.blob();
}
