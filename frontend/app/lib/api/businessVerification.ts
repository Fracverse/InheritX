/** Business ownership verification (owner side). */
import {
  walletFetch,
  walletRequest,
  walletUpload,
  type WalletSigner,
} from "./walletRequest";

export type VerificationStatus =
  | "not_submitted"
  | "submitted"
  | "more_information_required"
  | "approved"
  | "rejected";

export type VerificationDocumentType =
  | "registration_certificate"
  | "ownership_evidence"
  | "authorization_document"
  | "additional_evidence";

export interface VerificationDocument {
  id: string;
  document_type: VerificationDocumentType;
  filename: string;
  content_type: string;
  size_bytes: number;
  uploaded_at: string;
}

export interface BusinessVerification {
  business_id: string;
  business_name: string;
  registration_number: string;
  country: string;
  status: VerificationStatus;
  submitted_at: string | null;
  reviewed_at: string | null;
  feedback: string | null;
  requested_documents: VerificationDocumentType[];
  requirements: Array<{
    document_type: VerificationDocumentType;
    label: string;
    description: string;
    required: boolean;
  }>;
  missing_documents: VerificationDocumentType[];
  documents: VerificationDocument[];
  history: Array<{
    id: number;
    actor: "owner" | "reviewer";
    action: "submitted" | "documents_requested" | "approved" | "rejected";
    message: string | null;
    requested_documents: VerificationDocumentType[];
    created_at: string;
  }>;
  can_submit_evidence: boolean;
}

const MAX_BYTES = 10 * 1024 * 1024;
const CONTENT_TYPES = ["application/pdf", "image/jpeg", "image/png"];
export const VERIFICATION_ACCEPT = CONTENT_TYPES.join(",");

/** Early feedback only; the backend checks the actual contents. */
export function validateVerificationFile(file: File): string | null {
  if (!CONTENT_TYPES.includes(file.type)) return "Choose a PDF, PNG or JPEG file.";
  if (file.size === 0) return "This file is empty.";
  if (file.size > MAX_BYTES) return "Files can be at most 10 MB.";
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

const path = (businessId: string, suffix = "") =>
  `/api/businesses/${encodeURIComponent(businessId)}/verification${suffix}`;

type Envelope = { data: BusinessVerification };

export async function getVerification(
  signer: WalletSigner,
  businessId: string,
): Promise<BusinessVerification> {
  return (await walletRequest<Envelope>(signer, "GET", path(businessId))).data;
}

export async function uploadVerificationDocument(
  signer: WalletSigner,
  businessId: string,
  documentType: VerificationDocumentType,
  file: File,
  onProgress: (fraction: number) => void,
): Promise<BusinessVerification> {
  const payload = {
    document_type: documentType,
    filename: file.name,
    content_type: file.type,
    content_base64: await readBase64(file),
  };
  const result = await walletUpload<Envelope>(
    signer,
    path(businessId, "/documents"),
    payload,
    onProgress,
  );
  return result.data;
}

export async function submitVerification(
  signer: WalletSigner,
  businessId: string,
  message: string,
): Promise<BusinessVerification> {
  return (
    await walletRequest<Envelope>(signer, "POST", path(businessId, "/submit"), {
      message,
    })
  ).data;
}

export async function downloadVerificationDocument(
  signer: WalletSigner,
  businessId: string,
  documentId: string,
): Promise<Blob> {
  const response = await walletFetch(
    signer,
    "GET",
    path(businessId, `/documents/${encodeURIComponent(documentId)}/download`),
  );
  return response.blob();
}
