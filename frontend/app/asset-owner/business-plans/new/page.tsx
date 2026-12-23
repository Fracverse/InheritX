"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useWallet } from "@/context/WalletContext";
import type { BusinessAsset } from "@/app/lib/api/businessAssets";
import { ApiError } from "@/app/lib/api/client";
import { sendSigned } from "@/app/lib/api/walletSignature";
import {
  AssetSelection,
  unavailableSelections,
} from "@/components/business-succession/AssetSelection";
import { PlanReview } from "@/components/business-succession/PlanReview";
import { SubmittedPlan } from "@/components/business-succession/SubmittedPlan";
import {
  SuccessorForm,
  validateDraftSuccessors,
} from "@/components/business-succession/SuccessorForm";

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

const errorText = (error: unknown) =>
  error instanceof Error && error.message
    ? error.message
    : "Something went wrong. Try again.";

export default function BusinessPlanWizardPage() {
  const { address } = useWallet();
  // Remounts for another wallet, whose businesses and drafts are different.
  return <BusinessPlanWizard key={address} />;
}

function BusinessPlanWizard() {
  const { address, signMessage } = useWallet();
  const [step, setStep] = useState(0);
  const [draft, setDraft] = useState<Draft>(empty);
  const [businesses, setBusinesses] = useState<
    Array<{ id: string; name: string }>
  >([]);
  const [assets, setAssets] = useState<BusinessAsset[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState("");
  const [submitted, setSubmitted] = useState<{
    id: string;
    successors: Successor[];
  } | null>(null);
  const latestLoad = useRef(0);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const update = <K extends keyof Draft>(key: K, value: Draft[K]) =>
    setDraft((current) => ({ ...current, [key]: value }));

  const signer = useMemo(
    () => (address ? { address, signMessage } : null),
    [address, signMessage],
  );
  const signedRequest = useCallback(
    async (path: string, method: string, value?: unknown) => {
      if (!signer) throw new Error("Connect the business owner wallet first.");
      return sendSigned(signer, path, method, value);
    },
    [signer],
  );

  useEffect(() => {
    if (!address) return;
    let live = true;
    void signedRequest("/api/business-access", "GET")
      .then((result) => {
        if (live)
          setBusinesses(
            (result?.businesses ?? [])
              // Only the owner may save or submit a plan.
              .filter(
                (b: { your_role?: string }) =>
                  !b.your_role || b.your_role === "owner",
              )
              .map((b: { id: string; name: string }) => ({
                id: b.id,
                name: b.name,
              })),
          );
      })
      .catch((error) => {
        if (live) setMessage(errorText(error));
      });
    return () => {
      live = false;
    };
  }, [address, signedRequest]);

  // Requests run one at a time because each needs its own wallet signature.
  async function loadBusiness(businessId: string) {
    const load = ++latestLoad.current;
    setAssets([]);
    setLoadError("");
    setMessage("");
    if (!businessId) {
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const result = await signedRequest(
        `/api/businesses/${businessId}/assets`,
        "GET",
      );
      if (load !== latestLoad.current) return;
      setAssets(result?.data ?? []);
      const saved = await signedRequest(
        `/api/businesses/${businessId}/succession-draft`,
        "GET",
      ).catch((error) => {
        if (error instanceof ApiError && error.statusCode === 404) return null;
        throw error;
      });
      if (load !== latestLoad.current) return;
      if (Array.isArray(saved?.successors)) {
        // A draft is stored as sent, so older or partial ones can lack fields.
        const successors = saved.successors.map(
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
          businessId,
          successors,
          assets: Array.isArray(saved.assets) ? saved.assets : [],
          assetAllocations: saved.assetAllocations ?? {},
        });
        setMessage("Your saved draft was loaded.");
      }
    } catch (error) {
      if (load === latestLoad.current) setLoadError(errorText(error));
    } finally {
      if (load === latestLoad.current) setLoading(false);
    }
  }
  function selectBusiness(businessId: string) {
    // Assets belong to one business, so a selection never carries over.
    setDraft((current) => ({
      ...current,
      businessId,
      assets: [],
      assetAllocations: {},
    }));
    void loadBusiness(businessId);
  }

  const allocationTotal = useMemo(
    () =>
      draft.successors.reduce(
        (sum, successor) => sum + Number(successor.allocation || 0),
        0,
      ),
    [draft.successors],
  );
  const chosenAssets = assets.filter((asset) =>
    draft.assets.includes(asset.id),
  );
  const selectedAssets: Asset[] = chosenAssets.map((asset) => ({
    id: asset.id,
    name: asset.name,
    // The API sends quantities as decimal strings.
    quantity: asset.quantity ? Number(asset.quantity) : undefined,
  }));
  /** Covers exactly the current successors, so a removed one keeps no share. */
  const assetAllocationState = (asset: Asset): AssetAllocation => {
    const saved = draft.assetAllocations[asset.id];
    return {
      mode: saved?.mode ?? "percentage",
      amounts: Object.fromEntries(
        draft.successors.map((successor) => [
          successor.id,
          saved
            ? Number(saved.amounts[successor.id] ?? 0)
            : Number(successor.allocation || 0),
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
  const defaultSplitIssue = !draft.successors.every(
    ({ allocation }) =>
      Number.isInteger(allocation) && allocation >= 1 && allocation <= 100,
  )
    ? "Give every successor a whole default percentage from 1 to 100."
    : allocationTotal !== 100
      ? "Default successor percentages must total 100%."
      : null;
  /** What still has to be fixed in each step, or null when it is complete. */
  const stepIssues: (string | null)[] = [
    draft.businessId ? null : "Select a business to continue.",
    loading
      ? "Loading assets and any saved draft…"
      : loadError
        ? "Load the business's assets to continue."
        : unavailableSelections(assets, draft.assets).length > 0
          ? "Remove the assets that are no longer available."
          : draft.assets.length === 0
            ? "Select at least one eligible asset."
            : null,
    validateDraftSuccessors(draft.successors).isValid
      ? null
      : "Complete a valid name, email and relationship for every successor, without duplicates.",
    defaultSplitIssue ??
      (allocationIssues.length > 0
        ? "Correct the asset allocations to continue."
        : null),
    conditionsValid ? null : "Correct the succession conditions to continue.",
  ];
  const isComplete = stepIssues.every((issue) => issue === null);
  const stepIssue = stepIssues[step] ?? null;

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
    setBusy(true);
    setMessage("");
    try {
      await signedRequest(
        `/api/businesses/${draft.businessId}/succession-draft`,
        "PUT",
        draft,
      );
      setMessage("Draft saved.");
    } catch (error) {
      setMessage(`The draft was not saved. ${errorText(error)}`);
    } finally {
      setBusy(false);
    }
  }
  async function submit() {
    if (!isComplete) return;
    setBusy(true);
    setMessage("");
    const successors = draft.successors.map((successor) => ({
      ...successor,
      name: successor.name.trim(),
      email: successor.email.trim(),
      wallet: successor.wallet.trim(),
      relationship: successor.relationship.trim(),
    }));
    try {
      const plan = await signedRequest(
        `/api/businesses/${draft.businessId}/succession-plans`,
        "POST",
        {
          ...draft,
          successors,
          assetAllocations: Object.fromEntries(
            selectedAssets.map((asset) => [
              asset.id,
              assetAllocationState(asset),
            ]),
          ),
        },
      );
      // The plan is stored: a leftover draft must not look like a failed submission.
      await signedRequest(
        `/api/businesses/${draft.businessId}/succession-draft`,
        "DELETE",
      ).catch(() => undefined);
      setSubmitted({ id: plan.id, successors });
    } catch (error) {
      const rejected =
        error instanceof ApiError
          ? error.response?.ineligible_assets
          : undefined;
      if (Array.isArray(rejected)) {
        // Show the backend's decision in the asset step, where it can be fixed.
        setAssets((current) =>
          current.map((asset) => {
            const match = rejected.find(
              (item: { id: string }) => item.id === asset.id,
            );
            return match
              ? {
                  ...asset,
                  eligible_for_plan: false,
                  ineligibility_reason: match.reason,
                }
              : asset;
          }),
        );
        setStep(1);
      }
      setMessage(errorText(error));
    } finally {
      setBusy(false);
    }
  }

  if (submitted && signer)
    return (
      <main className="mx-auto max-w-3xl space-y-6 p-6 text-slate-100">
        <h1 className="text-3xl font-semibold">Succession plan submitted</h1>
        <SubmittedPlan
          businessId={draft.businessId}
          planId={submitted.id}
          successors={submitted.successors}
          signer={signer}
        />
      </main>
    );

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
      {!address && (
        <p role="status">Connect the business owner wallet to continue.</p>
      )}
      {step === 0 && (
        <label className="block">
          Registered business
          <select
            className="mt-2 w-full rounded bg-slate-900 p-3"
            value={draft.businessId}
            onChange={(e) => selectBusiness(e.target.value)}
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
      {step === 1 &&
        (loading ? (
          <p>Loading assets and any saved draft…</p>
        ) : loadError ? (
          <p role="alert">
            Could not load this business. {loadError}{" "}
            <button
              className="underline"
              onClick={() => void loadBusiness(draft.businessId)}
            >
              Try again
            </button>
          </p>
        ) : (
          <AssetSelection
            businessId={draft.businessId}
            assets={assets}
            selected={draft.assets}
            onChange={(selected) => update("assets", selected)}
          />
        ))}
      {step === 2 && (
        <SuccessorForm
          successors={draft.successors}
          onChange={(successors) => update("successors", successors)}
          createSuccessor={() => makeSuccessor(0)}
        />
      )}
      {step === 3 && (
        <section className="space-y-4">
          <h2>Allocate each selected asset</h2>
          <p>
            Choose percentage splits or whole-unit quantities when an asset has
            a quantity. Every configured percentage split must total 100%.
          </p>
          <fieldset className="space-y-2 rounded border border-white/10 p-3">
            <legend className="px-2 font-medium">Default split</legend>
            <p>Used for every asset without its own allocation.</p>
            {draft.successors.map((successor) => (
              <label key={successor.id} className="block">
                {successor.name}{" "}
                <input
                  aria-label={`Default share for ${successor.name}`}
                  type="number"
                  min="1"
                  max="100"
                  step="1"
                  value={successor.allocation}
                  onChange={(event) =>
                    update(
                      "successors",
                      draft.successors.map((item) =>
                        item.id === successor.id
                          ? { ...item, allocation: Number(event.target.value) }
                          : item,
                      ),
                    )
                  }
                />{" "}
                %
              </label>
            ))}
            {defaultSplitIssue && <p role="alert">{defaultSplitIssue}</p>}
          </fieldset>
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
          <PlanReview
            businessName={
              businesses.find((b) => b.id === draft.businessId)?.name ?? ""
            }
            assets={chosenAssets}
            successors={draft.successors}
          />
          <h3 className="font-medium">Allocations</h3>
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
          {stepIssues.map(
            (issue) =>
              issue && (
                <p key={issue} role="alert">
                  {issue}
                </p>
              ),
          )}
          <p>
            Submitting records the plan for review. It does not transfer asset
            ownership.
          </p>
        </section>
      )}
      {message && <p role="status">{message}</p>}
      {stepIssue && (
        <p id="step-issue" className="text-sm text-white/70">
          {stepIssue}
        </p>
      )}
      <footer className="flex justify-between">
        <button disabled={step === 0} onClick={() => setStep(step - 1)}>
          Back
        </button>
        <button
          disabled={busy || loading || !draft.businessId}
          onClick={() => void save()}
        >
          Save draft
        </button>
        {step < 5 ? (
          <button
            disabled={stepIssue !== null}
            aria-describedby={stepIssue ? "step-issue" : undefined}
            onClick={() => setStep(step + 1)}
          >
            Continue
          </button>
        ) : (
          <button disabled={busy || !isComplete} onClick={() => void submit()}>
            {busy ? "Submitting…" : "Submit plan"}
          </button>
        )}
      </footer>
    </main>
  );
}
