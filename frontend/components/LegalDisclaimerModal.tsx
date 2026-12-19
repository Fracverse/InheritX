"use client";

import { useEffect, useState } from "react";
import { Check, FileText, ShieldAlert } from "lucide-react";

const STORAGE_KEY = "inheritx:legal_ack";

export default function LegalDisclaimerModal() {
  const [open, setOpen] = useState<boolean>(() => {
    if (typeof window === "undefined") return false;
    return !localStorage.getItem(STORAGE_KEY);
  });
  const [agreed, setAgreed] = useState(false);

  useEffect(() => {
    if (agreed && open) {
      try {
        localStorage.setItem(
          STORAGE_KEY,
          JSON.stringify({
            acknowledgedAt: new Date().toISOString(),
            version: 1,
          }),
        );
      } catch {
        // localStorage may be unavailable in some environments.
      }
      setOpen(false);
    }
  }, [agreed, open]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-labelledby="legal-modal-title"
    >
      <div className="w-full max-w-md mx-4 rounded-2xl border border-slate-700 bg-[#161E22] p-6 shadow-2xl text-slate-300">
        <div className="flex items-start gap-3 mb-4">
          <ShieldAlert className="w-6 h-6 text-cyan-400 shrink-0" />
          <h2 id="legal-modal-title" className="text-lg font-semibold text-white">
            Legal Disclaimer &amp; Jurisdiction Compliance
          </h2>
        </div>
        <p className="text-sm text-slate-400 mb-6 leading-relaxed">
          InheritX uses non-custodial smart contracts. By proceeding you
          acknowledge that you understand the risks of self-custody, that you
          are responsible for your own keys, and that use of this protocol may
          be restricted in your jurisdiction. You agree to the Terms of
          Service.
        </p>
        <div className="flex items-start gap-3 mb-6">
          <input
            id="legal-terms-checkbox"
            type="checkbox"
            className="w-4 h-4 rounded border-slate-600 bg-[#161E22] text-cyan-400 focus:ring-cyan-400"
            checked={agreed}
            onChange={(e) => setAgreed(e.target.checked)}
          />
          <label
            htmlFor="legal-terms-checkbox"
            className="text-sm text-slate-300 cursor-pointer select-none"
          >
            I have read and accept the <span className="text-cyan-400 underline underline-offset-4 hover:text-cyan-300">Terms of Service</span>
          </label>
        </div>
        <button
          onClick={() => setAgreed(true)}
          disabled={!agreed}
          className="w-full py-2.5 rounded-lg border border-cyan-400/30 bg-cyan-400/10 text-cyan-400 font-medium disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
        >
          I Understand &amp; Continue
        </button>
        <div className="mt-4 flex justify-end gap-2">
          <button
            onClick={() => setOpen(false)}
            className="text-xs text-slate-500 hover:text-slate-300 underline"
          >
            Not now
          </button>
          <a
            href="/Guidelines/terms-and-conditions"
            className="text-xs text-cyan-400 underline"
          >
            View terms
          </a>
        </div>
      </div>
    </div>
  );
}
