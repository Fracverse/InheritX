"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { useRouter } from "next/navigation";
import { StrKey } from "@stellar/stellar-sdk";
import { useWallet } from "@/context/WalletContext";

type Successor = {
  id: string;
  name: string;
  email: string;
  wallet: string;
  relationship: string;
  allocation: number;
};
type AllocationMode = "percentage" | "quantity";
type AssetAllocation = {
  mode: AllocationMode;
  amounts: Record<string, number>;
};
type Asset = {
  id: string;
  name: string;
  can_remove?: boolean;
  quantity?: number;
};
type Draft = {
  businessId: string;
  assets: string[];
  successors: Successor[];
  assetAllocations: Record<string, AssetAllocation>;
  condition:
    "owner_death" | "incapacity" | "inactivity" | "scheduled" | "manual";
  inactivityDays: number;
  gracePeriodDays: number;
  scheduledDate: string;
  guardianCount: number;
};

const makeSuccessor = (allocation = 100): Successor => ({
  id: crypto.randomUUID(),
  name: "",
  email: "",
  wallet: "",
  relationship: "",
  allocation,
});
const empty: Draft = {
  businessId: "",
  assets: [],
  successors: [makeSuccessor()],
  assetAllocations: {},
  condition: "owner_death",
  inactivityDays: 90,
  gracePeriodDays: 30,
  scheduledDate: "",
  guardianCount: 1,
};
const steps = [
  "Business",
  "Assets",
  "Successors",
  "Allocations",
  "Conditions",
  "Review",
];

function validConditions(draft: Draft) {
  const guardiansValid =
    Number.isInteger(draft.guardianCount) &&
    draft.guardianCount >= 1 &&
    draft.guardianCount <= 5;
  const graceValid =
    Number.isInteger(draft.gracePeriodDays) &&
    draft.gracePeriodDays >= 0 &&
    draft.gracePeriodDays <= 365;
  const inactivityValid =
    draft.condition !== "inactivity" ||
    (Number.isInteger(draft.inactivityDays) &&
      draft.inactivityDays >= 1 &&
      draft.inactivityDays <= 3650);
  const scheduledValid =
    draft.condition !== "scheduled" ||
    (Boolean(draft.scheduledDate) &&
      new Date(`${draft.scheduledDate}T23:59:59`).getTime() > Date.now());
  const noConflictingSchedule =
    draft.condition === "scheduled" || !draft.scheduledDate;
  return (
    guardiansValid &&
    graceValid &&
    inactivityValid &&
    scheduledValid &&
    noConflictingSchedule
  );
}

export default function BusinessPlanWizardPage() {
  const router = useRouter();
  const { address, signMessage } = useWallet();
  const [step, setStep] = useState(0);
  const [draft, setDraft] = useState<Draft>(empty);
  const [businesses, setBusinesses] = useState<
    Array<{ id: string; name: string }>
  >([]);
  const [assets, setAssets] = useState<Asset[]>([]);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const update = <K extends keyof Draft>(key: K, value: Draft[K]) =>
    setDraft((current) => ({ ...current, [key]: value }));

  const signedRequest = useCallback(
    async (path: string, method: string, value?: unknown) => {
      if (!address) throw new Error("Connect the business owner wallet first.");
      const timestamp = Math.floor(Date.now() / 1000);
      const body = value === undefined ? "" : JSON.stringify(value);
      const signed = await signMessage(`${timestamp}.${body}`);
      const response = await fetch(
        `${process.env.NEXT_PUBLIC_API_URL ?? ""}${path}`,
        {
          method,
          headers: {
            "Content-Type": "application/json",
            "X-Public-Key": Array.from(
              StrKey.decodeEd25519PublicKey(address),
              (b) => b.toString(16).padStart(2, "0"),
            ).join(""),
            "X-Timestamp": String(timestamp),
            "X-Signature": signed,
          },
          ...(value === undefined ? {} : { body }),
        },
      );
      if (!response.ok) throw new Error(`Request failed (${response.status})`);
      return response.status === 204 ? null : response.json();
    },
    [address, signMessage],
  );

  useEffect(() => {
    if (!address) return;
    let live = true;
    void signedRequest("/api/business-access", "GET")
      .then((result) => {
        if (live)
          setBusinesses(
            (result?.businesses ?? []).map(
              (b: { id: string; name: string }) => ({ id: b.id, name: b.name }),
            ),
          );
      })
      .catch((error) => setMessage(error.message));
    return () => {
      live = false;
    };
  }, [address, signedRequest]);

  useEffect(() => {
    if (!draft.businessId) return;
    let live = true;
    void signedRequest(
      `/api/businesses/${draft.businessId}/succession-draft`,
      "GET",
    )
      .then((saved) => {
        if (!live || !saved) return;
        const successors = (saved.successors ?? empty.successors).map(
          (successor: Partial<Successor>, index: number) => ({
            ...makeSuccessor(
              Number(successor.allocation ?? (index === 0 ? 100 : 0)),
            ),
            ...successor,
            id: successor.id ?? crypto.randomUUID(),
          }),
        );
        setDraft({
          ...empty,
          ...saved,
          successors,
          assetAllocations: saved.assetAllocations ?? {},
        });
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [draft.businessId, signedRequest]);

  useEffect(() => {
    if (!draft.businessId || !address) return;
    let live = true;
    void signedRequest(`/api/businesses/${draft.businessId}/assets`, "GET")
      .then((result) => {
        if (live) setAssets(result?.assets ?? []);
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [draft.businessId, address, signedRequest]);

  const allocationTotal = useMemo(
    () =>
      draft.successors.reduce(
        (sum, successor) => sum + Number(successor.allocation || 0),
        0,
      ),
    [draft.successors],
  );
  const selectedAssets = assets.filter((asset) =>
    draft.assets.includes(asset.id),
  );
  const assetAllocationState = (asset: Asset) => {
    const saved = draft.assetAllocations[asset.id];
    if (saved) return saved;
    return {
      mode: "percentage" as const,
      amounts: Object.fromEntries(
        draft.successors.map((successor) => [
          successor.id,
          Number(successor.allocation || 0),
        ]),
      ),
    };
  };
  const allocationIssues = selectedAssets.flatMap((asset) => {
    const config = assetAllocationState(asset);
    const amounts = draft.successors.map((successor) =>
      Number(config.amounts[successor.id] ?? 0),
    );
    const total = amounts.reduce((sum, amount) => sum + amount, 0);
    if (config.mode === "percentage" && total !== 100)
      return [
        `${asset.name}: percentage allocation totals ${total}%, expected 100%.`,
      ];
    if (
      config.mode === "quantity" &&
      (!asset.quantity || total > asset.quantity)
    )
      return [`${asset.name}: assigned quantity exceeds the available amount.`];
    if (total <= 0) return [`${asset.name}: assign at least one successor.`];
    return [];
  });
  const conditionsValid = validConditions(draft);
  const successorDetailsValid =
    draft.successors.length > 0 &&
    draft.successors.every((s) => s.name.trim() && /.+@.+\..+/.test(s.email));
  const canContinue =
    step === 0
      ? Boolean(draft.businessId)
      : step === 2
        ? successorDetailsValid
        : step === 3
          ? selectedAssets.length > 0 && allocationIssues.length === 0
          : step === 4
            ? conditionsValid
            : true;

  function setAssetAllocation(
    asset: Asset,
    mode: AllocationMode,
    successorId: string,
    value: number,
  ) {
    const current = assetAllocationState(asset);
    update("assetAllocations", {
      ...draft.assetAllocations,
      [asset.id]: {
        mode,
        amounts: {
          ...current.amounts,
          [successorId]: Math.max(0, Number.isFinite(value) ? value : 0),
        },
      },
    });
  }

  async function save() {
    if (!draft.businessId) return;
    await signedRequest(
      `/api/businesses/${draft.businessId}/succession-draft`,
      "PUT",
      draft,
    );
  }
  async function submit() {
    if (
      !address ||
      !draft.businessId ||
      !successorDetailsValid ||
      allocationTotal !== 100 ||
      !conditionsValid ||
      allocationIssues.length > 0
    )
      return;
    setBusy(true);
    setMessage("");
    try {
      const plan = await signedRequest(
        `/api/businesses/${draft.businessId}/succession-plans`,
        "POST",
        draft,
      );
      await signedRequest(
        `/api/businesses/${draft.businessId}/succession-draft`,
        "DELETE",
      );
      setMessage(
        `Plan submitted for review (${plan.id}). Submission does not transfer asset ownership.`,
      );
    } catch (error) {
      setMessage(
        error instanceof Error ? error.message : "Could not submit the plan.",
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="mx-auto max-w-3xl space-y-6 p-6 text-slate-100">
      <header>
        <p className="text-sm text-primary">Business succession</p>
        <h1 className="text-3xl font-semibold">Create a succession plan</h1>
        <p>
          Step {step + 1} of 6 · {steps[step]}
        </p>
      </header>
      <nav aria-label="Progress" className="grid grid-cols-6 gap-2">
        {steps.map((name, index) => (
          <span
            key={name}
            aria-current={step === index ? "step" : undefined}
            className={`rounded p-2 text-center text-xs ${index === step ? "bg-primary text-slate-950" : "bg-white/10"}`}
          >
            {index + 1}. {name}
          </span>
        ))}
      </nav>
      {step === 0 && (
        <label className="block">
          Registered business
          <select
            className="mt-2 w-full rounded bg-slate-900 p-3"
            value={draft.businessId}
            onChange={(e) => update("businessId", e.target.value)}
          >
            <option value="">Select a business</option>
            {businesses.map((b) => (
              <option key={b.id} value={b.id}>
                {b.name}
              </option>
            ))}
          </select>
        </label>
      )}
      {step === 1 && (
        <section>
          <h2>Select eligible assets</h2>
          {assets.length === 0 && (
            <p>
              No eligible business assets are available. Register and verify an
              asset before continuing.
            </p>
          )}
          {assets.map((asset) => (
            <label key={asset.id} className="block p-3">
              <input
                type="checkbox"
                disabled={asset.can_remove === false}
                checked={draft.assets.includes(asset.id)}
                onChange={(e) =>
                  update(
                    "assets",
                    e.target.checked
                      ? [...draft.assets, asset.id]
                      : draft.assets.filter((id) => id !== asset.id),
                  )
                }
              />{" "}
              {asset.name}
              {asset.quantity ? ` · ${asset.quantity} available` : ""}
            </label>
          ))}
        </section>
      )}
      {step === 2 && (
        <section>
          <h2>Designated successors</h2>
          {draft.successors.map((successor, index) => (
            <div
              key={successor.id}
              className="grid gap-2 rounded border border-white/10 p-3"
            >
              <input
                aria-label={`Successor ${index + 1} name`}
                placeholder="Full name"
                value={successor.name}
                onChange={(e) =>
                  update(
                    "successors",
                    draft.successors.map((item) =>
                      item.id === successor.id
                        ? { ...item, name: e.target.value }
                        : item,
                    ),
                  )
                }
              />
              <input
                aria-label={`Successor ${index + 1} email`}
                placeholder="Email"
                value={successor.email}
                onChange={(e) =>
                  update(
                    "successors",
                    draft.successors.map((item) =>
                      item.id === successor.id
                        ? { ...item, email: e.target.value }
                        : item,
                    ),
                  )
                }
              />
              <input
                aria-label={`Successor ${index + 1} wallet`}
                placeholder="Wallet address (optional)"
                value={successor.wallet}
                onChange={(e) =>
                  update(
                    "successors",
                    draft.successors.map((item) =>
                      item.id === successor.id
                        ? { ...item, wallet: e.target.value }
                        : item,
                    ),
                  )
                }
              />
              <input
                aria-label={`Successor ${index + 1} relationship`}
                placeholder="Relationship"
                value={successor.relationship}
                onChange={(e) =>
                  update(
                    "successors",
                    draft.successors.map((item) =>
                      item.id === successor.id
                        ? { ...item, relationship: e.target.value }
                        : item,
                    ),
                  )
                }
              />
              <button
                type="button"
                disabled={draft.successors.length < 2}
                onClick={() =>
                  update(
                    "successors",
                    draft.successors.filter((item) => item.id !== successor.id),
                  )
                }
              >
                Remove
              </button>
            </div>
          ))}
          <button
            type="button"
            onClick={() =>
              update("successors", [...draft.successors, makeSuccessor(0)])
            }
          >
            Add successor
          </button>
        </section>
      )}
      {step === 3 && (
        <section className="space-y-4">
          <h2>Allocate each selected asset</h2>
          <p>
            Choose percentage splits or whole-unit quantities when an asset has
            a quantity. Every configured percentage split must total 100%.
          </p>
          {selectedAssets.length === 0 && (
            <p role="alert">
              Select at least one asset before assigning successors.
            </p>
          )}
          {selectedAssets.map((asset) => {
            const config = assetAllocationState(asset);
            const total = draft.successors.reduce(
              (sum, successor) =>
                sum + Number(config.amounts[successor.id] ?? 0),
              0,
            );
            return (
              <fieldset
                key={asset.id}
                className="space-y-2 rounded border border-white/10 p-3"
              >
                <legend className="px-2 font-medium">{asset.name}</legend>
                <label>
                  Allocation type{" "}
                  <select
                    aria-label={`${asset.name} allocation type`}
                    value={config.mode}
                    onChange={(event) =>
                      update("assetAllocations", {
                        ...draft.assetAllocations,
                        [asset.id]: {
                          ...config,
                          mode: event.target.value as AllocationMode,
                        },
                      })
                    }
                  >
                    <option value="percentage">Percentage</option>
                    {asset.quantity && asset.quantity > 1 && (
                      <option value="quantity">Quantity</option>
                    )}
                  </select>
                </label>
                {draft.successors.map((successor) => (
                  <label key={successor.id} className="block">
                    {successor.name || successor.email || "Successor"}{" "}
                    <input
                      aria-label={`${asset.name} allocation for ${successor.name || successor.email || successor.id}`}
                      type="number"
                      min="0"
                      max={config.mode === "percentage" ? 100 : asset.quantity}
                      step="1"
                      value={config.amounts[successor.id] ?? 0}
                      onChange={(event) =>
                        setAssetAllocation(
                          asset,
                          config.mode,
                          successor.id,
                          Number(event.target.value),
                        )
                      }
                    />{" "}
                    {config.mode === "percentage" ? "%" : "units"}
                  </label>
                ))}
                <p aria-live="polite">
                  Allocated: {total}
                  {config.mode === "percentage"
                    ? "%"
                    : ` / ${asset.quantity ?? 0} units`}
                </p>
                {config.mode === "quantity" &&
                  total < (asset.quantity ?? 0) && (
                    <p role="status">
                      {(asset.quantity ?? 0) - total} units remain unallocated.
                    </p>
                  )}
                {allocationIssues
                  .filter((issue) => issue.startsWith(`${asset.name}:`))
                  .map((issue) => (
                    <p key={issue} role="alert">
                      {issue}
                    </p>
                  ))}
              </fieldset>
            );
          })}
        </section>
      )}
      {step === 4 && (
        <section className="space-y-4">
          <h2>Succession conditions</h2>
          <label className="block">
            Trigger type
            <select
              className="ml-2 rounded bg-slate-900 p-2"
              value={draft.condition}
              onChange={(event) =>
                update("condition", event.target.value as Draft["condition"])
              }
            >
              <option value="owner_death">Owner death</option>
              <option value="incapacity">Incapacity</option>
              <option value="inactivity">Owner inactivity</option>
              <option value="scheduled">Scheduled date</option>
              <option value="manual">Owner initiated</option>
            </select>
          </label>
          {draft.condition === "inactivity" && (
            <label className="block">
              Inactive for (days)
              <input
                aria-label="Inactive for days"
                type="number"
                min="1"
                max="3650"
                value={draft.inactivityDays}
                onChange={(event) =>
                  update("inactivityDays", Number(event.target.value))
                }
              />
            </label>
          )}
          {draft.condition === "scheduled" && (
            <label className="block">
              Succession date
              <input
                aria-label="Succession date"
                type="date"
                value={draft.scheduledDate}
                onChange={(event) =>
                  update("scheduledDate", event.target.value)
                }
              />
            </label>
          )}
          <label className="block">
            Grace period (days)
            <input
              aria-label="Grace period days"
              type="number"
              min="0"
              max="365"
              value={draft.gracePeriodDays}
              onChange={(event) =>
                update("gracePeriodDays", Number(event.target.value))
              }
            />
          </label>
          <label className="block">
            Guardians required
            <input
              aria-label="Guardians required"
              type="number"
              min="1"
              max="5"
              value={draft.guardianCount}
              onChange={(event) =>
                update("guardianCount", Number(event.target.value))
              }
            />
          </label>
          <p>
            {draft.condition === "inactivity"
              ? `A trigger becomes eligible after ${draft.inactivityDays} inactive days, followed by a ${draft.gracePeriodDays}-day grace period.`
              : draft.condition === "scheduled"
                ? `A trigger becomes eligible on ${draft.scheduledDate || "the selected date"}, followed by a ${draft.gracePeriodDays}-day grace period.`
                : `This condition requires ${draft.guardianCount} guardian approval(s). A trigger only makes the plan eligible; it does not complete an asset transfer.`}
          </p>
          {!conditionsValid && (
            <p role="alert">
              Choose a valid future date and supported duration, and require
              between one and five guardians.
            </p>
          )}
        </section>
      )}
      {step === 5 && (
        <section className="space-y-2">
          <h2>Review</h2>
          <p>
            Business: {businesses.find((b) => b.id === draft.businessId)?.name}
          </p>
          <p>Assets selected: {selectedAssets.length}</p>
          {selectedAssets.map((asset) => {
            const config = assetAllocationState(asset);
            const total = Object.values(config.amounts).reduce(
              (sum, value) => sum + Number(value || 0),
              0,
            );
            return (
              <p key={asset.id}>
                {asset.name}:{" "}
                {draft.successors
                  .map(
                    (successor) =>
                      `${successor.name || successor.email} ${config.amounts[successor.id] ?? 0}${config.mode === "percentage" ? "%" : " units"}`,
                  )
                  .join(", ")}{" "}
                ·{" "}
                {config.mode === "percentage"
                  ? `total ${total}%`
                  : `${(asset.quantity ?? 0) - total} unallocated`}
              </p>
            );
          })}
          <p>
            Successor default split:{" "}
            {draft.successors
              .map(
                (successor) =>
                  `${successor.name || successor.email} (${successor.allocation}%)`,
              )
              .join(", ")}
            ; total {allocationTotal}%
          </p>
          <p>
            Condition: {draft.condition}; inactivity: {draft.inactivityDays}{" "}
            days; grace period: {draft.gracePeriodDays} days; scheduled date:{" "}
            {draft.scheduledDate || "none"}; guardian approvals:{" "}
            {draft.guardianCount}
          </p>
          {allocationIssues.map((issue) => (
            <p key={issue} role="alert">
              {issue}
            </p>
          ))}
          {allocationTotal !== 100 && (
            <p role="alert">Default successor percentages must total 100%.</p>
          )}
          <p>
            Submitting records the plan for review. It does not transfer asset
            ownership.
          </p>
        </section>
      )}
      {message && <p role="status">{message}</p>}
      <footer className="flex justify-between">
        <button disabled={step === 0} onClick={() => setStep(step - 1)}>
          Back
        </button>
        <button
          onClick={() => void save().then(() => setMessage("Draft saved."))}
        >
          Save draft
        </button>
        {step < 5 ? (
          <button disabled={!canContinue} onClick={() => setStep(step + 1)}>
            Continue
          </button>
        ) : (
          <button
            disabled={
              busy ||
              allocationTotal !== 100 ||
              allocationIssues.length > 0 ||
              !conditionsValid ||
              !successorDetailsValid
            }
            onClick={() => void submit()}
          >
            {busy ? "Submitting…" : "Submit plan"}
          </button>
        )}
      </footer>
    </main>
  );
}
