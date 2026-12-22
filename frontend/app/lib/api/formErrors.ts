import { ApiError } from "./client";

export interface FormSubmitError {
  message: string;
  /** Keyed like the validators' errors, e.g. `successors.0.walletAddress`. */
  fieldErrors: Record<string, string>;
}

const RECOVERY = "Your entries have been kept.";

/** `successors.0.wallet_address` -> `successors.0.walletAddress` */
function toFieldKey(key: string): string {
  return key.replace(/_([a-z0-9])/g, (_, char: string) => char.toUpperCase());
}

/** Reads `{ "errors": { "<field>": "message" | ["message", ...] } }`. */
function readFieldErrors(response: unknown): Record<string, string> {
  const errors = (response as { errors?: unknown } | null | undefined)?.errors;
  if (!errors || typeof errors !== "object" || Array.isArray(errors)) return {};

  const fieldErrors: Record<string, string> = {};
  for (const [key, value] of Object.entries(errors)) {
    const message = Array.isArray(value) ? value[0] : value;
    if (typeof message === "string" && message) fieldErrors[toFieldKey(key)] = message;
  }
  return fieldErrors;
}

function readServerMessage(response: unknown): string | undefined {
  const body = response as { error?: unknown; message?: unknown } | null | undefined;
  return [body?.error, body?.message].find(
    (value): value is string => typeof value === "string" && value !== "",
  );
}

/** Turns anything a form submission can throw into text a user can act on. */
export function toFormSubmitError(error: unknown): FormSubmitError {
  const only = (message: string): FormSubmitError => ({ message, fieldErrors: {} });

  if (!(error instanceof ApiError)) {
    return only(
      error instanceof Error && error.message
        ? error.message
        : `Something went wrong. ${RECOVERY} Please try again.`,
    );
  }

  const status = error.statusCode;

  if (status === undefined) {
    // `fetch` reports connection failures as a TypeError. Anything else without
    // a status failed locally, such as a declined wallet signature.
    return only(
      (error.cause as Error | undefined)?.name === "TypeError"
        ? `Could not reach the server. ${RECOVERY} Check your connection and try again.`
        : error.message,
    );
  }
  if (status === 408 || status === 504) {
    return only(
      `The server took too long to respond, so your submission may still have been received. ${RECOVERY} Check whether it was saved before trying again.`,
    );
  }
  if (status === 429) {
    return only(`Too many requests. ${RECOVERY} Wait a moment and try again.`);
  }
  if (status >= 500) {
    // Server error bodies can contain internal details, so they are not shown.
    return only(
      `The server could not process your submission. ${RECOVERY} Please try again later.`,
    );
  }

  const fieldErrors = readFieldErrors(error.response);
  const fallback =
    status === 401
      ? "Your session has expired. Reconnect your wallet and try again."
      : status === 403
        ? "You do not have permission to do this."
        : Object.keys(fieldErrors).length > 0
          ? "Some details were not accepted. Correct them and try again."
          : `Your submission was not accepted. ${RECOVERY} Check your details and try again.`;

  return { message: readServerMessage(error.response) ?? fallback, fieldErrors };
}
