"use client";

import { useRef, useState, type FormEvent } from "react";
import type { RequestConfig } from "@/app/lib/api/client";
import { toFormSubmitError, type FormSubmitError } from "@/app/lib/api/formErrors";
import type { ValidationResult } from "@/app/lib/validation/inheritancePlan";

/**
 * The API client retries failed requests by default. Repeating a create request
 * that timed out can store it twice, so submissions are sent exactly once.
 */
const SUBMIT_REQUEST_CONFIG: RequestConfig = { retry: false };

interface UseValidatedSubmitOptions<T> {
  /**
   * Current form values, owned by the form and never modified here, so a failed
   * submission cannot lose them. Pass the state object itself (or a memoised
   * one): its identity is how the hook knows whether anything has changed.
   */
  values: T;
  validate: (values: T) => ValidationResult;
  /** Pass `config` to the API call. Reject to report a failure. */
  onSubmit: (values: T, config: RequestConfig) => Promise<unknown> | void;
}

function valueAt(values: unknown, key: string): unknown {
  return key
    .split(".")
    .reduce<unknown>(
      (value, part) => (value as Record<string, unknown> | null | undefined)?.[part],
      values,
    );
}

/** Validation, error and duplicate-submission handling for a form or wizard step. */
export function useValidatedSubmit<T>({
  values,
  validate,
  onSubmit,
}: UseValidatedSubmitOptions<T>) {
  const inFlight = useRef(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [touched, setTouched] = useState<ReadonlySet<string>>(new Set());
  const [showAllErrors, setShowAllErrors] = useState(false);
  const [failure, setFailure] = useState<{ error: FormSubmitError; values: T } | null>(
    null,
  );
  const [submitted, setSubmitted] = useState<{ values: T } | null>(null);

  const validation = validate(values);
  const isSubmitted = submitted !== null && submitted.values === values;

  const errors: Record<string, string> = {};
  // A server error applies to the value that was sent; hide it once edited.
  for (const [key, message] of Object.entries(failure?.error.fieldErrors ?? {})) {
    if (valueAt(failure?.values, key) === valueAt(values, key)) errors[key] = message;
  }
  for (const [key, message] of Object.entries(validation.errors)) {
    if (showAllErrors || touched.has(key)) errors[key] = message;
  }

  let formError: string | null = null;
  if (failure) {
    formError = failure.error.message;
  } else if (showAllErrors && !validation.isValid) {
    formError = "Correct the following before continuing.";
  }

  const handleSubmit = async (event?: FormEvent) => {
    event?.preventDefault();
    // The ref also stops a second click that lands before React re-renders.
    if (inFlight.current || isSubmitted) return;

    setFailure(null);
    if (!validation.isValid) {
      setShowAllErrors(true);
      return;
    }

    inFlight.current = true;
    setIsSubmitting(true);
    try {
      await onSubmit(values, SUBMIT_REQUEST_CONFIG);
      setSubmitted({ values });
      setShowAllErrors(false);
      setTouched(new Set());
    } catch (error) {
      setFailure({ error: toFormSubmitError(error), values });
    } finally {
      inFlight.current = false;
      setIsSubmitting(false);
    }
  };

  return {
    /** Errors to display now: touched fields, or all after a submit attempt. */
    errors,
    /** Form-level message for `FormErrorBanner`. */
    formError,
    isValid: validation.isValid,
    isSubmitting,
    /** True after a success, until the values change. */
    isSubmitted,
    /** Call on blur with the field's error key. */
    touch: (key: string) => setTouched((current) => new Set(current).add(key)),
    handleSubmit,
  };
}
