"use client";

import Link from "next/link";
import { useId, useState } from "react";
import type { BusinessAsset } from "@/app/lib/api/businessAssets";
import { categoryLabel, holdingLabel, valueLabel } from "@/app/lib/businessAssetDisplay";

const CONTROL = "mt-1 w-full rounded bg-slate-900 p-2";

/** Selected ids that are no longer registered, or no longer eligible. */
export function unavailableSelections(assets: BusinessAsset[], selected: string[]): string[] {
  const eligible = new Set(
    assets.filter((asset) => asset.eligible_for_plan).map((asset) => asset.id),
  );
  return selected.filter((id) => !eligible.has(id));
}

interface AssetSelectionProps {
  businessId: string;
  assets: BusinessAsset[];
  selected: string[];
  onChange: (selected: string[]) => void;
}

export function AssetSelection({ businessId, assets, selected, onChange }: AssetSelectionProps) {
  const idPrefix = useId();
  const [search, setSearch] = useState("");
  const [category, setCategory] = useState("");
  const [eligibleOnly, setEligibleOnly] = useState(false);

  const categories = [...new Set(assets.map((asset) => asset.category))].sort();
  const term = search.trim().toLowerCase();
  const visible = assets.filter(
    (asset) =>
      (!category || asset.category === category) &&
      (!eligibleOnly || asset.eligible_for_plan) &&
      [asset.name, asset.description, asset.identifier].some((text) =>
        text?.toLowerCase().includes(term),
      ),
  );
  const unavailable = unavailableSelections(assets, selected);
  const registerLink = (
    <Link
      href={`/asset-owner/businesses/${encodeURIComponent(businessId)}/assets`}
      className="underline"
    >
      Register an asset
    </Link>
  );

  return (
    <section className="space-y-4">
      <h2>Select eligible assets</h2>
      {unavailable.length > 0 && (
        <div role="alert" className="rounded border border-amber-400/40 p-3 text-amber-200">
          {unavailable.length} selected asset(s) can no longer be included in this plan.{" "}
          <button
            type="button"
            className="underline"
            onClick={() => onChange(selected.filter((id) => !unavailable.includes(id)))}
          >
            Remove unavailable assets
          </button>
        </div>
      )}
      {assets.length === 0 ? (
        <p>This business has no registered assets. {registerLink}</p>
      ) : (
        <>
          <div className="grid gap-3 sm:grid-cols-2">
            <label>
              Search assets
              <input
                type="search"
                className={CONTROL}
                value={search}
                onChange={(event) => setSearch(event.target.value)}
              />
            </label>
            <label>
              Filter by category
              <select
                className={CONTROL}
                value={category}
                onChange={(event) => setCategory(event.target.value)}
              >
                <option value="">All categories</option>
                {categories.map((value) => (
                  <option key={value} value={value}>
                    {categoryLabel(value)}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <button
            type="button"
            aria-pressed={eligibleOnly}
            onClick={() => setEligibleOnly(!eligibleOnly)}
            className={`rounded border px-3 py-1 text-sm ${eligibleOnly ? "border-primary text-primary" : "border-white/20"}`}
          >
            Eligible only
          </button>
          <p aria-live="polite" className="text-sm text-white/70">
            {selected.length} selected · showing {visible.length} of {assets.length}
          </p>
          {visible.length === 0 && <p>No assets match your search and filters.</p>}
          <ul className="space-y-2">
            {visible.map((asset) => {
              const checked = selected.includes(asset.id);
              const detailsId = `${idPrefix}-${asset.id}`;
              const assignments = asset.plans.filter((plan) => plan.blocks_removal);
              return (
                <li
                  key={asset.id}
                  className={`flex gap-3 rounded border p-3 ${checked ? "border-primary" : "border-white/10"}`}
                >
                  <input
                    id={`${detailsId}-input`}
                    type="checkbox"
                    className="mt-1"
                    aria-describedby={detailsId}
                    // An ineligible asset that is already selected can still be cleared.
                    disabled={!asset.eligible_for_plan && !checked}
                    checked={checked}
                    onChange={(event) =>
                      onChange(
                        event.target.checked
                          ? [...selected, asset.id]
                          : selected.filter((id) => id !== asset.id),
                      )
                    }
                  />
                  <div className="min-w-0">
                    <label htmlFor={`${detailsId}-input`} className="font-medium">
                      {asset.name}
                    </label>
                    <div id={detailsId} className="text-sm text-white/70">
                      <p>
                        {categoryLabel(asset.category)} · {holdingLabel(asset)} · {valueLabel(asset)}
                      </p>
                      {asset.description && <p>{asset.description}</p>}
                      {asset.eligible_for_plan ? (
                        <p className="text-emerald-300">Eligible</p>
                      ) : (
                        <p className="text-amber-200">
                          Not eligible: {asset.ineligibility_reason ?? "Unavailable"}.
                        </p>
                      )}
                      {assignments.map((plan) => (
                        <p key={plan.id}>
                          Assigned to{" "}
                          {plan.kind === "business_succession"
                            ? "business succession plan"
                            : "inheritance plan"}{" "}
                          {plan.id.slice(0, 8)} ({plan.status.toLowerCase().replace(/_/g, " ")})
                        </p>
                      ))}
                    </div>
                  </div>
                </li>
              );
            })}
          </ul>
          <p className="text-sm">Not listed? {registerLink}</p>
        </>
      )}
    </section>
  );
}
