"use client";

import { useState } from "react";
import { adminAPI } from "@/app/lib/api/admin";

export interface APYRate {
  asset: string;
  yieldRateBps: number;
}

const DEFAULT_RATES: APYRate[] = [
  { asset: "XLM", yieldRateBps: 0 },
  { asset: "USDC", yieldRateBps: 0 },
  { asset: "EURC", yieldRateBps: 0 },
];

export function APYConfigForm() {
  const [rates, setRates] = useState<APYRate[]>(DEFAULT_RATES);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const handleChange = (index: number, field: keyof APYRate, value: string) => {
    setRates((prev) =>
      prev.map((r, i) => (i === index ? { ...r, [field]: value as any } : r)),
    );
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setMessage(null);

    // Validate: positive basis points required.
    const invalid = rates.find((r) => !r.yieldRateBps || r.yieldRateBps <= 0);
    if (invalid) {
      setMessage({ kind: "err", text: `Yield rate for ${invalid.asset} must be a positive number of basis points.` });
      setSaving(false);
      return;
    }

    try {
      // Confirmation step: persist via admin API.
      await adminAPI.updateYieldRates({ rates });
      setMessage({ kind: "ok", text: "Yield rates updated successfully." });
    } catch {
      setMessage({ kind: "err", text: "Failed to update yield rates. Backend may be unavailable." });
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="bg-[#161E22] border border-[#2A3338] rounded-2xl p-6 space-y-5">
      <div className="flex items-start gap-3">
        <div className="w-8 h-8 rounded-lg bg-[#33C5E014] flex items-center justify-center shrink-0">
          <svg className="w-5 h-5 text-[#33C5E0]" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 6v6m0 0v6m0-6h6m-6 0H6" /></svg>
        </div>
        <div>
          <h3 className="font-semibold text-white">Admin APY Configuration</h3>
          <p className="text-xs text-slate-400 mt-1">
            Update yield calculator base APY basis points for supported assets. Changes apply to new yield calculations without redeploying the backend.
          </p>
        </div>
      </div>

      <form onSubmit={handleSave} className="space-y-3">
        {rates.map((rate, index) => (
          <div key={rate.asset} className="flex items-center gap-4 border border-[#2A3338]/50 bg-[#0A0F11]/40 rounded-xl p-3">
            <span className="w-20 text-xs font-medium text-slate-300">{rate.asset}</span>
            <input
              type="number"
              min={1}
              step={1}
              value={rates[index].yieldRateBps === 0 ? "" : rates[index].yieldRateBps}
              onChange={(e) => handleChange(index, "yieldRateBps", e.target.value)}
              placeholder="bps"
              className="w-24 bg-[#0A0F11] border border-[#2A3338] rounded-lg px-3 py-2 text-sm text-slate-200 focus:outline-none focus:border-[#33C5E0] transition-colors"
            />
            <span className="text-[10px] text-slate-500">basis points</span>
          </div>
        ))}
        <p className="text-[10px] text-slate-500">
          Validation: each asset requires a positive basis-point value before the form can be saved.
        </p>
        <button
          type="submit"
          disabled={saving}
          className="w-full py-2.5 rounded-lg bg-[#33C5E0] text-black font-medium hover:bg-cyan-300 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
        >
          {saving ? "Saving…" : "Confirm & Save APY Rates"}
        </button>
      </form>

      {message && (
        <div
          className={`rounded-lg border px-3 py-2 text-sm ${
            message.kind === "ok"
              ? "bg-[#48BB7814] border-[#48BB7840] text-[#48BB78]"
              : "bg-[#F5656514] border-[#F5656540] text-[#F56565]"
          }`}
        >
          {message.text}
        </div>
      )}
    </div>
  );
}
