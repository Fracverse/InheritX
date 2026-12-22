/**
 * Succession-plan document centre API client.
 *
 * Access is decided by the backend on every call; this client only
 * authenticates the caller, with a wallet signature or a bearer token.
 */

import { StrKey } from "@stellar/stellar-sdk";
import { ApiError } from "./client";

export const DOCUMENT_CATEGORIES = [
  { id: "registration", label: "Registration documents" },
  { id: "ownership_evidence", label: "Ownership evidence" },
  { id: "asset_supporting", label: "Asset supporting documents" },
  { id: "succession_agreement", label: "Succession agreements" },
] as const;

export type DocumentCategory = (typeof DOCUMENT_CATEGORIES)[number]["id"];

export interface DocumentVersion {
  version: number;
  filename: string;
  content_type: string;
  size_bytes: number;
  sha256: string;
  status: "processing" | "available" | "failed";
  failure_reason: string | null;
  uploaded_by: string;
  created_at: string;
}

export interface PlanDocument {
  id: string;
  category: DocumentCategory;
  title: string;
  created_at: string;
  access: "owner_only" | "shared";
  /** Empty for viewers, who are not told who else has access. */
  shared_with: string[];
  /** Newest first. */
  versions: DocumentVersion[];
}

export interface PlanDocumentList {
  can_manage: boolean;
  documents: PlanDocument[];
}

export type UploadStage = "reading" | "authorizing" | "processing";

export const DOCUMENT_ACCEPT = ".pdf,.png,.jpg,.jpeg";
export const MAX_DOCUMENT_BYTES = 10 * 1024 * 1024;
const UPLOAD_TIMEOUT_MS = 120_000;
const REQUEST_TIMEOUT_MS = 30_000;

export type DocumentAuth =
  | { type: "token"; token: string }
  | {
      type: "wallet";
      address: string;
      signMessage: (message: string) => Promise<string>;
    };

/** Early feedback only; the backend validates the actual contents. */
export function validateDocumentFile(file: File): string | null {
  if (!/\.(pdf|png|jpe?g)$/i.test(file.name))
    return "Choose a PDF, PNG or JPEG file.";
  if (file.size === 0) return "This file is empty.";
  if (file.size > MAX_DOCUMENT_BYTES) return "Files can be at most 10 MB.";
  return null;
}

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}

function signatureToHex(signature: string): string {
  if (/^[0-9a-f]{128}$/i.test(signature)) return signature;
  return toHex(Uint8Array.from(atob(signature), (char) => char.charCodeAt(0)));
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

export class PlanDocumentsAPI {
  private lastTimestamp = 0;

  constructor(
    private auth: DocumentAuth,
    private baseUrl: string = process.env.NEXT_PUBLIC_API_URL ||
      "http://localhost:8080",
  ) {}

  private async authHeaders(body: string): Promise<Record<string, string>> {
    if (this.auth.type === "token")
      return { Authorization: `Bearer ${this.auth.token}` };
    // Each signature is accepted once and ed25519 is deterministic, so two
    // requests in the same second need different timestamps.
    const timestamp = Math.max(
      Math.floor(Date.now() / 1000),
      this.lastTimestamp + 1,
    );
    this.lastTimestamp = timestamp;
    const signature = await this.auth.signMessage(`${timestamp}.${body}`);
    return {
      "X-Public-Key": toHex(StrKey.decodeEd25519PublicKey(this.auth.address)),
      "X-Timestamp": String(timestamp),
      "X-Signature": signatureToHex(signature),
    };
  }

  /** Never retried: a signed request is single-use. */
  private async request(
    method: "GET" | "POST" | "PUT",
    path: string,
    payload?: unknown,
    onAuthorized?: () => void,
  ): Promise<Response> {
    const body = payload === undefined ? "" : JSON.stringify(payload);
    const headers = await this.authHeaders(body);
    if (body) headers["Content-Type"] = "application/json";
    onAuthorized?.();

    const controller = new AbortController();
    const timer = setTimeout(
      () => controller.abort(),
      onAuthorized ? UPLOAD_TIMEOUT_MS : REQUEST_TIMEOUT_MS,
    );
    let response: Response;
    try {
      response = await fetch(`${this.baseUrl}${path}`, {
        method,
        headers,
        body: body || undefined,
        cache: "no-store",
        signal: controller.signal,
      });
    } catch {
      throw new ApiError(
        controller.signal.aborted
          ? "The request timed out. Refresh to check its status."
          : "Could not reach the document service. Please try again.",
      );
    } finally {
      clearTimeout(timer);
    }
    if (!response.ok) {
      const data = await response.json().catch(() => null);
      throw new ApiError(
        data?.error || `Request failed with status ${response.status}`,
        response.status,
      );
    }
    return response;
  }

  private path(planId: string, suffix = ""): string {
    return `/api/plans/${encodeURIComponent(planId)}/documents${suffix}`;
  }

  async list(planId: string): Promise<PlanDocumentList> {
    const response = await this.request("GET", this.path(planId));
    return (await response.json()).data;
  }

  private async upload(
    path: string,
    file: File,
    fields: object,
    onStage?: (stage: UploadStage) => void,
  ): Promise<PlanDocument> {
    const problem = validateDocumentFile(file);
    if (problem) throw new Error(problem);
    onStage?.("reading");
    const content_base64 = await readBase64(file);
    onStage?.("authorizing");
    const response = await this.request(
      "POST",
      path,
      { ...fields, filename: file.name, content_base64 },
      () => onStage?.("processing"),
    );
    return (await response.json()).data;
  }

  create(
    planId: string,
    file: File,
    fields: {
      category: DocumentCategory;
      title: string;
      shared_with: string[];
    },
    onStage?: (stage: UploadStage) => void,
  ): Promise<PlanDocument> {
    return this.upload(this.path(planId), file, fields, onStage);
  }

  addVersion(
    planId: string,
    documentId: string,
    file: File,
    onStage?: (stage: UploadStage) => void,
  ): Promise<PlanDocument> {
    return this.upload(
      this.path(planId, `/${documentId}/versions`),
      file,
      {},
      onStage,
    );
  }

  async setAccess(
    planId: string,
    documentId: string,
    sharedWith: string[],
  ): Promise<PlanDocument> {
    const response = await this.request(
      "PUT",
      this.path(planId, `/${documentId}/access`),
      { shared_with: sharedWith },
    );
    return (await response.json()).data;
  }

  async download(
    planId: string,
    documentId: string,
    version: DocumentVersion,
  ): Promise<void> {
    const response = await this.request(
      "GET",
      this.path(
        planId,
        `/${documentId}/versions/${version.version}/download`,
      ),
    );
    const url = URL.createObjectURL(await response.blob());
    const link = document.createElement("a");
    link.href = url;
    link.download = version.filename;
    document.body.appendChild(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
  }
}
