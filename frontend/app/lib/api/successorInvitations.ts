import { ApiError } from "./client";
import { sendSigned, type WalletSigner } from "./walletSignature";

/** `pending` is a stored successor who has not been sent an invitation. */
export type InvitationStatus = "pending" | "invited" | "accepted" | "declined";

export const INVITATION_STATUS_LABELS: Record<InvitationStatus, string> = {
  pending: "Not invited",
  invited: "Invited, awaiting response",
  accepted: "Accepted",
  declined: "Declined",
};

/**
 * Invitation status of a submitted plan's successors, keyed by lower-case email.
 * A successor without an entry has no invitation. That includes every successor
 * when the backend does not have the successor endpoint (404).
 */
export async function fetchInvitationStatuses(
  businessId: string,
  planId: string,
  signer: WalletSigner,
): Promise<Record<string, string>> {
  const path = `/api/businesses/${encodeURIComponent(businessId)}/succession-plans/${encodeURIComponent(planId)}/successors`;
  try {
    const rows: { email: string; status: string }[] = await sendSigned(signer, path, "GET");
    return Object.fromEntries(rows.map((row) => [row.email.toLowerCase(), row.status]));
  } catch (error) {
    if (error instanceof ApiError && error.statusCode === 404) return {};
    throw error;
  }
}
