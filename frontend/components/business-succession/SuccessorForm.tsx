"use client";

import { useState } from "react";
import { INVITATION_STATUS_LABELS } from "@/app/lib/api/successorInvitations";
import {
  MAX_NAME_LENGTH,
  MAX_RELATIONSHIP_LENGTH,
  MAX_SUCCESSORS,
  validateSuccessors,
} from "@/app/lib/validation/businessSuccession";
import type { ValidationResult } from "@/app/lib/validation/inheritancePlan";
import { FieldError, FormField } from "@/components/ui/FormField";

/** The successor fields of the saved draft and the submitted plan. */
export interface SuccessorFields {
  name: string;
  email: string;
  wallet: string;
  relationship: string;
}

/** Applies the shared rules, which call the wallet field `walletAddress`. */
export function validateDraftSuccessors(successors: SuccessorFields[]): ValidationResult {
  return validateSuccessors(
    successors.map(({ name, email, wallet, relationship }) => ({
      name,
      email,
      relationship,
      walletAddress: wallet,
    })),
  );
}

const FIELDS = [
  { key: "name", errorKey: "name", label: "Full name", required: true, maxLength: MAX_NAME_LENGTH },
  { key: "email", errorKey: "email", label: "Email", required: true, maxLength: 254 },
  {
    key: "wallet",
    errorKey: "walletAddress",
    label: "Wallet address",
    required: false,
    maxLength: 56,
    hint: "Optional. Leave blank if they do not have a Stellar wallet yet.",
  },
  {
    key: "relationship",
    errorKey: "relationship",
    label: "Relationship to the business",
    required: true,
    maxLength: MAX_RELATIONSHIP_LENGTH,
  },
] as const;

interface SuccessorFormProps<T extends SuccessorFields> {
  successors: T[];
  onChange: (successors: T[]) => void;
  createSuccessor: () => T;
}

export function SuccessorForm<T extends SuccessorFields>({
  successors,
  onChange,
  createSuccessor,
}: SuccessorFormProps<T>) {
  const { errors } = validateDraftSuccessors(successors);
  const [touched, setTouched] = useState<ReadonlySet<string>>(new Set());

  function remove(index: number) {
    onChange(successors.filter((_, i) => i !== index));
    // Rows are identified by position, so later rows move up by one.
    setTouched((current) => {
      const next = new Set<string>();
      for (const key of current) {
        const [row, field] = key.split(".");
        if (Number(row) === index) continue;
        next.add(`${Number(row) > index ? Number(row) - 1 : row}.${field}`);
      }
      return next;
    });
  }

  return (
    <section className="space-y-4">
      <h2>Designated successors</h2>
      <p className="text-sm text-white/70">
        Invitations can only be sent once the plan has been submitted.
      </p>
      {successors.map((successor, index) => (
        <fieldset key={index} className="grid gap-3 rounded border border-white/10 p-3">
          <legend className="px-2">
            Successor {index + 1}{" "}
            <span className="rounded bg-white/10 px-2 py-0.5 text-xs">
              {INVITATION_STATUS_LABELS.pending}
            </span>
          </legend>
          {FIELDS.map((field) => {
            const id = `${index}.${field.key}`;
            const isDuplicate = errors[`successors.${index}.${field.errorKey}`]?.startsWith("Another");
            // Duplicates show at once: the clash may come from editing another row.
            const visible = touched.has(id) || isDuplicate;
            return (
              <FormField
                key={field.key}
                label={field.label}
                required={field.required}
                hint={"hint" in field ? field.hint : undefined}
                error={visible ? errors[`successors.${index}.${field.errorKey}`] : undefined}
              >
                {(props) => (
                  <input
                    {...props}
                    aria-label={`Successor ${index + 1} ${field.key}`}
                    type={field.key === "email" ? "email" : "text"}
                    maxLength={field.maxLength}
                    value={successor[field.key]}
                    onBlur={() => setTouched((current) => new Set(current).add(id))}
                    onChange={(event) =>
                      onChange(
                        successors.map((item, i) =>
                          i === index ? { ...item, [field.key]: event.target.value } : item,
                        ),
                      )
                    }
                  />
                )}
              </FormField>
            );
          })}
          <button
            type="button"
            aria-label={`Remove successor ${index + 1}`}
            disabled={successors.length < 2}
            onClick={() => remove(index)}
            className="justify-self-start text-sm underline disabled:opacity-40"
          >
            Remove
          </button>
        </fieldset>
      ))}
      <FieldError message={errors.successors} />
      <button
        type="button"
        disabled={successors.length >= MAX_SUCCESSORS}
        onClick={() => onChange([...successors, createSuccessor()])}
        className="rounded border border-white/20 px-3 py-2 text-sm disabled:opacity-40"
      >
        Add successor
      </button>
    </section>
  );
}
