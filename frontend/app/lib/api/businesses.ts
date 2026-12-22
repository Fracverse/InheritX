import { StrKey } from "@stellar/stellar-sdk";
import { apiClient } from "./client";

export type BusinessProfile = {
  id: string; name: string; description: string; industry: string;
  registration_number: string; country: string; address: string; website: string;
  logo_url: string; registration_documents: string[]; plan_ids: string[]; status: string;
  created_at: string; your_role: string;
};
export type BusinessAccessState = { businesses: BusinessProfile[]; invitations: unknown[] };

export function validateBusinessProfile(input: {
  name: string; industry: string; country: string; website?: string;
  logo_url?: string; registration_documents: string[];
}): string[] {
  const errors: string[] = [];
  if (!input.name.trim()) errors.push("Business name is required.");
  if (!input.industry.trim()) errors.push("Industry is required.");
  if (!input.country.trim()) errors.push("Country of registration is required.");
  for (const [label, value] of [["Website", input.website], ["Logo", input.logo_url]] as const) {
    if (value?.trim() && !/^https?:\/\//i.test(value.trim())) errors.push(`${label} must use an HTTP or HTTPS URL.`);
  }
  if (input.registration_documents.length > 10) errors.push("Upload no more than 10 registration documents.");
  return errors;
}

export function configureBusinessSignature(kit: unknown, address: string) {
  apiClient.setSignatureAuth(createBusinessSignature(kit, address));
}

function createBusinessSignature(kit: unknown, address: string) {
  const wallet = kit as { signMessage?: (payload: string, options?: { address?: string }) => Promise<string | { signedMessage: string }> };
  if (!wallet.signMessage) throw new Error("This wallet does not support secure business profile access.");
  const signer = wallet.signMessage;
  const sign = async (payload: Uint8Array) => {
    const result = await signer(new TextDecoder().decode(payload), { address });
    const encoded = typeof result === "string" ? result : result.signedMessage;
    if (/^[0-9a-f]{128}$/i.test(encoded)) return encoded;
    return Array.from(Uint8Array.from(atob(encoded), (character) => character.charCodeAt(0)), (byte) => byte.toString(16).padStart(2, "0")).join("");
  };
  const publicKey = Array.from(StrKey.decodeEd25519PublicKey(address), (byte) => byte.toString(16).padStart(2, "0")).join("");
  return { publicKey, sign };
}

export async function uploadBusinessDocument(kit: unknown, address: string, file: File) {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let start = 0; start < bytes.length; start += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(start, start + 0x8000));
  }
  configureBusinessSignature(kit, address);
  try {
    return await apiClient.post<{ document_id: string; url: string }>("/api/business-documents/upload", {
      filename: file.name,
      content_type: file.type,
      content_base64: btoa(binary),
    }, { retry: false, timeout: 60_000 });
  } finally { apiClient.setSignatureAuth(null); }
}

export async function openBusinessDocument(kit: unknown, address: string, documentId: string) {
  const preview = window.open("about:blank", "_blank");
  if (!preview) throw new Error("Allow popups to open this document.");
  const { publicKey, sign } = createBusinessSignature(kit, address);
  const timestamp = Math.floor(Date.now() / 1000).toString();
  const signature = await sign(new TextEncoder().encode(`${timestamp}.`));
  const response = await fetch(`${process.env.NEXT_PUBLIC_API_URL || "http://localhost:8080"}/api/kyc/documents/${encodeURIComponent(documentId)}`, {
    headers: { "X-Public-Key": publicKey, "X-Timestamp": timestamp, "X-Signature": signature },
  });
  if (!response.ok) { preview.close(); throw new Error("Could not retrieve this registration document."); }
  preview.location.href = URL.createObjectURL(await response.blob());
}

export async function getBusinessAccess(kit: unknown, address: string): Promise<BusinessAccessState> {
  configureBusinessSignature(kit, address);
  try { return await apiClient.get<BusinessAccessState>("/api/business-access"); }
  finally { apiClient.setSignatureAuth(null); }
}
