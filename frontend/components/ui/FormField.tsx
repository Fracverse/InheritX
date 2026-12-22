"use client";

import { useId, type ReactNode } from "react";

interface FieldErrorProps {
  id?: string;
  message?: string;
}

/** Also usable on its own for group errors, such as an allocation total. */
export function FieldError({ id, message }: FieldErrorProps) {
  if (!message) return null;
  return (
    <p id={id} className="mt-1 text-xs text-red-300">
      {message}
    </p>
  );
}

interface FieldControlProps {
  id: string;
  className: string;
  "aria-required"?: true;
  "aria-invalid"?: true;
  "aria-describedby"?: string;
}

interface FormFieldProps {
  label: string;
  error?: string;
  hint?: string;
  required?: boolean;
  /** Spread the given props onto the input, select or textarea. */
  children: (controlProps: FieldControlProps) => ReactNode;
}

export function FormField({ label, error, hint, required, children }: FormFieldProps) {
  const id = useId();
  const errorId = `${id}-error`;
  const hintId = `${id}-hint`;
  const describedBy = [hint && hintId, error && errorId].filter(Boolean).join(" ");

  return (
    <div className="flex flex-col">
      <label htmlFor={id} className="mb-1.5 text-xs font-medium text-slate-400">
        {label}
        {required && (
          <span aria-hidden="true" className="text-red-300">
            {" *"}
          </span>
        )}
      </label>
      {children({
        id,
        className: `rounded-lg border bg-[#0A0F11] px-4 py-3 text-sm text-slate-100 outline-none transition-colors placeholder:text-slate-600 focus:border-primary ${
          error ? "border-red-400/70" : "border-white/10"
        }`,
        "aria-required": required || undefined,
        "aria-invalid": error ? true : undefined,
        "aria-describedby": describedBy || undefined,
      })}
      {hint && (
        <p id={hintId} className="mt-1 text-xs text-slate-500">
          {hint}
        </p>
      )}
      <FieldError id={errorId} message={error} />
    </div>
  );
}
