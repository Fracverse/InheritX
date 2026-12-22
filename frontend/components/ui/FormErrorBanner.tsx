"use client";

import { AlertCircle } from "lucide-react";

interface FormErrorBannerProps {
  message: string | null;
  /**
   * The form's current field errors. They are repeated here so that an error
   * for something the form does not render is never silently dropped.
   */
  errors?: Record<string, string>;
}

export function FormErrorBanner({ message, errors = {} }: FormErrorBannerProps) {
  if (!message) return null;
  const details = [...new Set(Object.values(errors))];

  return (
    <div
      role="alert"
      className="flex items-start gap-2 rounded-xl border border-red-500/20 bg-red-500/5 px-4 py-3 text-xs text-red-300"
    >
      <AlertCircle size={14} aria-hidden="true" className="mt-0.5 shrink-0 text-red-400" />
      <div>
        <p>{message}</p>
        {details.length > 0 && (
          <ul className="mt-1 list-disc pl-4">
            {details.map((detail) => (
              <li key={detail}>{detail}</li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
