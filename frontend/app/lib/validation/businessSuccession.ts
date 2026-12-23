/**
 * Validation rules shared by every Business Succession form.
 *
 * Validators return the same `ValidationResult` as the inheritance plan forms.
 * Error keys are dotted paths into the validated value (`successors.0.email`),
 * so a form can look up the message for any field directly. Numeric fields are
 * strings because that is what form inputs hold.
 */
import {
  isValidStellarAccount,
  percentageToBasisPoints,
  type ValidationResult,
} from "./inheritancePlan";

// Mirrors MAX_NAME_CHARS in backend/src/business_access.rs.
export const MAX_NAME_LENGTH = 120;
export const MAX_RELATIONSHIP_LENGTH = 100;
export const MAX_DESCRIPTION_LENGTH = 2000;
export const MAX_ADDRESS_LENGTH = 500;
export const MAX_IDENTIFIER_LENGTH = 100;

// Mirror the limits in contracts/inheritance-contract/src/lib.rs.
export const MAX_SUCCESSORS = 10;
export const MAX_GUARDIANS = 5;
export const MIN_GRACE_PERIOD_DAYS = 7;
export const MAX_GRACE_PERIOD_DAYS = 5 * 365;

/** The contract sets no upper bound; this only catches typing mistakes. */
export const MAX_INACTIVITY_DAYS = 10 * 365;

export const ASSET_CATEGORIES = [
  "company_shares",
  "funds",
  "digital_assets",
  "equipment",
  "property",
  "intellectual_property",
] as const;
export type AssetCategory = (typeof ASSET_CATEGORIES)[number];

/** The contract's other conditions (oracle, health) are not owner-configurable. */
export const TRIGGER_CONDITIONS = ["inactivity", "time", "manual"] as const;
export type TriggerCondition = (typeof TRIGGER_CONDITIONS)[number];

export interface BusinessRegistrationDraft {
  name: string;
  ownerName: string;
  description: string;
  industry: string;
  registrationNumber: string;
  /** ISO 3166-1 alpha-2 code. */
  country: string;
  address: string;
  website: string;
}

export interface BusinessAssetDraft {
  name: string;
  description: string;
  category: AssetCategory | "";
  /** Whether `holding` is a percentage owned or a number of units. */
  holdingType: "percentage" | "quantity";
  holding: string;
  estimatedValue: string;
  currency: string;
  /** Serial number, share certificate, title deed, contract address, etc. */
  identifier: string;
}

export interface SuccessorDraft {
  name: string;
  email: string;
  /** Optional: a successor may not have a wallet yet. */
  walletAddress: string;
  relationship: string;
}

export interface AllocationDraft {
  assetId: string;
  successorId: string;
  percentage: string;
}

export interface TriggerSettingsDraft {
  /** The plan becomes eligible when any one of these is met. */
  conditions: TriggerCondition[];
  inactivityDays: string;
  /** YYYY-MM-DD, as produced by `<input type="date">`. */
  triggerDate: string;
  gracePeriodDays: string;
  guardians: string[];
  guardianThreshold: string;
}

type Errors = Record<string, string>;

const EMAIL_PATTERN = /^[^\s@]+@[^\s@.]+(\.[^\s@.]+)+$/;
const REGISTRATION_NUMBER_PATTERN = /^[\p{L}\p{N}][\p{L}\p{N}\s./-]*$/u;
const CURRENCY_PATTERN = /^[A-Z0-9]{3,12}$/;

function toResult(errors: Errors): ValidationResult {
  return { isValid: Object.keys(errors).length === 0, errors };
}

/** Checks presence and length. Lengths count code points, like the backend. */
function checkText(
  errors: Errors,
  key: string,
  label: string,
  value: string,
  maxLength: number,
  required = true,
): boolean {
  const text = value.trim();
  if (!text) {
    if (required) errors[key] = `${label} is required.`;
    return false;
  }
  if ([...text].length > maxLength) {
    errors[key] = `${label} must be ${maxLength} characters or fewer.`;
    return false;
  }
  return true;
}

/** Parses a plain decimal. Rejects signs, exponents, hex and extra precision. */
function parseDecimal(value: string, maxDecimals: number): number | null {
  const match = /^\d+(?:\.(\d+))?$/.exec(value.trim());
  if (!match || (match[1]?.length ?? 0) > maxDecimals) return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}

function percentageError(label: string, value: string): string | undefined {
  if (!value.trim()) return `${label} is required.`;
  const parsed = parseDecimal(value, 2);
  if (parsed === null || parsed <= 0 || parsed > 100) {
    return `${label} must be between 0.01 and 100, with up to 2 decimal places.`;
  }
}

function checkWholeNumber(
  errors: Errors,
  key: string,
  label: string,
  value: string,
  min: number,
  max: number,
) {
  if (!value.trim()) {
    errors[key] = `${label} is required.`;
    return;
  }
  const parsed = parseDecimal(value, 0);
  if (parsed === null || parsed < min || parsed > max) {
    errors[key] = `${label} must be a whole number from ${min} to ${max}.`;
  }
}

function isWebUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return /^https?:$/.test(url.protocol) && /[^.]\.[^.]/.test(url.hostname);
  } catch {
    return false;
  }
}

export function validateBusinessRegistration(
  draft: BusinessRegistrationDraft,
): ValidationResult {
  const errors: Errors = {};

  checkText(errors, "name", "Business name", draft.name, MAX_NAME_LENGTH);
  checkText(errors, "ownerName", "Owner name", draft.ownerName, MAX_NAME_LENGTH);
  checkText(
    errors,
    "description",
    "Description",
    draft.description,
    MAX_DESCRIPTION_LENGTH,
    false,
  );
  checkText(errors, "industry", "Industry", draft.industry, MAX_NAME_LENGTH);
  checkText(errors, "address", "Business address", draft.address, MAX_ADDRESS_LENGTH);

  if (
    checkText(
      errors,
      "registrationNumber",
      "Registration number",
      draft.registrationNumber,
      MAX_IDENTIFIER_LENGTH,
    ) &&
    !REGISTRATION_NUMBER_PATTERN.test(draft.registrationNumber.trim())
  ) {
    errors.registrationNumber =
      "Registration number can only contain letters, numbers, spaces, dots, slashes and hyphens.";
  }

  if (!/^[A-Z]{2}$/.test(draft.country)) {
    errors.country = "Select the country of registration.";
  }

  if (draft.website.trim() && !isWebUrl(draft.website.trim())) {
    errors.website = "Enter a full web address, such as https://example.com.";
  }

  return toResult(errors);
}

/** An unfinished profile only needs a name, but what is filled in must be valid. */
export function validateBusinessDraft(draft: BusinessRegistrationDraft): ValidationResult {
  const { errors } = validateBusinessRegistration(draft);
  return toResult(
    Object.fromEntries(
      Object.entries(errors).filter(
        ([key]) => key === "name" || draft[key as keyof BusinessRegistrationDraft].trim(),
      ),
    ),
  );
}

export function validateBusinessAsset(draft: BusinessAssetDraft): ValidationResult {
  const errors: Errors = {};

  checkText(errors, "name", "Asset name", draft.name, MAX_NAME_LENGTH);
  checkText(
    errors,
    "description",
    "Description",
    draft.description,
    MAX_DESCRIPTION_LENGTH,
    false,
  );
  checkText(
    errors,
    "identifier",
    "Identification details",
    draft.identifier,
    MAX_IDENTIFIER_LENGTH,
  );

  if (!ASSET_CATEGORIES.some((category) => category === draft.category)) {
    errors.category = "Select an asset category.";
  }

  if (draft.holdingType === "percentage") {
    const error = percentageError("Ownership percentage", draft.holding);
    if (error) errors.holding = error;
  } else if (!((parseDecimal(draft.holding, 7) ?? 0) > 0)) {
    errors.holding =
      "Quantity must be a number greater than zero, with up to 7 decimal places.";
  }

  if (!((parseDecimal(draft.estimatedValue, 7) ?? 0) > 0)) {
    errors.estimatedValue =
      "Estimated value must be a number greater than zero, without commas or symbols.";
  }

  if (!CURRENCY_PATTERN.test(draft.currency.trim())) {
    errors.currency = "Enter a currency code, such as USD or XLM.";
  }

  return toResult(errors);
}

export function validateSuccessors(successors: SuccessorDraft[]): ValidationResult {
  const errors: Errors = {};
  const seenEmails = new Set<string>();
  const seenWallets = new Set<string>();

  if (successors.length === 0) {
    errors.successors = "Add at least one successor.";
  } else if (successors.length > MAX_SUCCESSORS) {
    errors.successors = `A plan can have at most ${MAX_SUCCESSORS} successors.`;
  }

  successors.forEach((successor, index) => {
    const key = `successors.${index}`;
    const email = successor.email.trim().toLowerCase();
    const wallet = successor.walletAddress.trim();

    checkText(errors, `${key}.name`, "Successor name", successor.name, MAX_NAME_LENGTH);
    checkText(
      errors,
      `${key}.relationship`,
      "Relationship to the business",
      successor.relationship,
      MAX_RELATIONSHIP_LENGTH,
    );

    if (!email) {
      errors[`${key}.email`] = "Email address is required.";
    } else if (email.length > 254 || !EMAIL_PATTERN.test(email)) {
      errors[`${key}.email`] = "Enter a valid email address.";
    } else if (seenEmails.has(email)) {
      errors[`${key}.email`] = "Another successor already uses this email address.";
    }
    seenEmails.add(email);

    if (wallet) {
      if (!isValidStellarAccount(wallet)) {
        errors[`${key}.walletAddress`] =
          "Enter a valid Stellar wallet address (starts with G).";
      } else if (seenWallets.has(wallet)) {
        errors[`${key}.walletAddress`] =
          "Another successor already uses this wallet address.";
      }
      seenWallets.add(wallet);
    }
  });

  return toResult(errors);
}

/**
 * Every selected asset must be allocated in full. Per-asset problems are keyed
 * `allocationTotals.<assetId>`.
 */
export function validateAllocations(
  allocations: AllocationDraft[],
  assets: { id: string; name: string }[],
  successorIds: string[],
): ValidationResult {
  const errors: Errors = {};
  const totals = new Map(assets.map((asset) => [asset.id, 0]));
  const seenPairs = new Set<string>();

  if (assets.length === 0) {
    errors.allocations = "Select at least one asset to allocate.";
  }

  allocations.forEach((allocation, index) => {
    const key = `allocations.${index}`;
    const pair = JSON.stringify([allocation.assetId, allocation.successorId]);

    // Rows can outlive an asset or successor removed in an earlier wizard step.
    if (!totals.has(allocation.assetId)) {
      errors[`${key}.assetId`] = "This asset is no longer part of the plan.";
    }
    if (!successorIds.includes(allocation.successorId)) {
      errors[`${key}.successorId`] = "Select a successor from this plan.";
    } else if (seenPairs.has(pair)) {
      errors[`${key}.successorId`] =
        "This successor already has an allocation for this asset.";
    }
    seenPairs.add(pair);

    const error = percentageError("Allocation", allocation.percentage);
    if (error) {
      errors[`${key}.percentage`] = error;
    } else if (totals.has(allocation.assetId)) {
      totals.set(
        allocation.assetId,
        totals.get(allocation.assetId)! +
          percentageToBasisPoints(Number(allocation.percentage)),
      );
    }
  });

  assets.forEach(({ id, name }) => {
    const total = totals.get(id)!;
    if (total !== 10_000) {
      errors[`allocationTotals.${id}`] =
        `Allocations for ${name} must total exactly 100% (currently ${total / 100}%).`;
    }
  });

  return toResult(errors);
}

/** Local calendar date as YYYY-MM-DD, which sorts chronologically. */
function toDateString(date: Date): string {
  const pad = (value: number, length: number) => String(value).padStart(length, "0");
  return `${pad(date.getFullYear(), 4)}-${pad(date.getMonth() + 1, 2)}-${pad(date.getDate(), 2)}`;
}

function isCalendarDate(value: string): boolean {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!match) return false;
  // Date rolls impossible dates over (31 Feb becomes 3 Mar), so compare back.
  const date = new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  return toDateString(date) === value;
}

/** Settings belonging to conditions that are not selected are ignored. */
export function validateTriggerSettings(
  draft: TriggerSettingsDraft,
  now: Date = new Date(),
): ValidationResult {
  const errors: Errors = {};

  if (draft.conditions.length === 0) {
    errors.conditions = "Select at least one succession condition.";
  } else if (
    draft.conditions.some((condition) => !TRIGGER_CONDITIONS.includes(condition))
  ) {
    errors.conditions = "Select only supported succession conditions.";
  }

  if (draft.conditions.includes("inactivity")) {
    checkWholeNumber(
      errors,
      "inactivityDays",
      "Inactivity period (days)",
      draft.inactivityDays,
      1,
      MAX_INACTIVITY_DAYS,
    );
  }

  if (draft.conditions.includes("time")) {
    if (!isCalendarDate(draft.triggerDate)) {
      errors.triggerDate = "Enter a valid succession date.";
    } else if (draft.triggerDate <= toDateString(now)) {
      errors.triggerDate = "Succession date must be in the future.";
    }
  }

  checkWholeNumber(
    errors,
    "gracePeriodDays",
    "Grace period (days)",
    draft.gracePeriodDays,
    MIN_GRACE_PERIOD_DAYS,
    MAX_GRACE_PERIOD_DAYS,
  );

  if (draft.guardians.length > MAX_GUARDIANS) {
    errors.guardians = `A plan can have at most ${MAX_GUARDIANS} guardians.`;
  }

  const seenGuardians = new Set<string>();
  draft.guardians.forEach((guardian, index) => {
    const wallet = guardian.trim();
    if (!isValidStellarAccount(wallet)) {
      errors[`guardians.${index}`] =
        "Enter a valid Stellar wallet address (starts with G).";
    } else if (seenGuardians.has(wallet)) {
      errors[`guardians.${index}`] = "This guardian has already been added.";
    }
    seenGuardians.add(wallet);
  });

  if (draft.guardians.length > 0) {
    checkWholeNumber(
      errors,
      "guardianThreshold",
      "Required guardian confirmations",
      draft.guardianThreshold,
      1,
      draft.guardians.length,
    );
  }

  return toResult(errors);
}
