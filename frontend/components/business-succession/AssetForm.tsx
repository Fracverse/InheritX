"use client";

import { useState } from "react";
import type { RequestConfig } from "@/app/lib/api/client";
import type { BusinessAsset, BusinessAssetInput } from "@/app/lib/api/businessAssets";
import { ASSET_CATEGORY_LABELS, isAssetCategory, trimDecimal } from "@/app/lib/businessAssetDisplay";
import {
  ASSET_CATEGORIES,
  MAX_DESCRIPTION_LENGTH,
  MAX_IDENTIFIER_LENGTH,
  MAX_NAME_LENGTH,
  validateBusinessAsset,
  type BusinessAssetDraft,
} from "@/app/lib/validation/businessSuccession";
import {
  percentageToBasisPoints,
  type ValidationResult,
} from "@/app/lib/validation/inheritancePlan";
import { FormErrorBanner } from "@/components/ui/FormErrorBanner";
import { FormField } from "@/components/ui/FormField";
import { useValidatedSubmit } from "@/hooks/useValidatedSubmit";

interface AssetFormValues extends BusinessAssetDraft {
  legalOwner: string;
  onChain: boolean;
  network: string;
  contractAddress: string;
}

const EMPTY: AssetFormValues = {
  name: "",
  description: "",
  category: "",
  holdingType: "percentage",
  holding: "",
  estimatedValue: "",
  currency: "USD",
  identifier: "",
  legalOwner: "",
  onChain: false,
  network: "",
  contractAddress: "",
};

function toValues(asset: BusinessAsset): AssetFormValues {
  const bps = asset.ownership_share_bps;
  return {
    name: asset.name,
    description: asset.description,
    category: isAssetCategory(asset.category) ? asset.category : "",
    holdingType: asset.quantity ? "quantity" : "percentage",
    holding: asset.quantity ? trimDecimal(asset.quantity) : bps ? String(bps / 100) : "",
    estimatedValue: asset.estimated_value ?? "",
    currency: asset.currency ?? "USD",
    identifier: asset.identifier,
    legalOwner: asset.declared_legal_owner ?? "",
    onChain: asset.ledger_type === "on_chain",
    network: asset.network ?? "",
    contractAddress: asset.contract_address ?? "",
  };
}

function validate(values: AssetFormValues): ValidationResult {
  const errors = { ...validateBusinessAsset(values).errors };
  // Stored with two decimal places; anything longer would be rounded.
  if (!errors.estimatedValue && /\.\d{3,}$/.test(values.estimatedValue.trim())) {
    errors.estimatedValue = "Estimated value can have up to 2 decimal places.";
  }
  if (values.onChain) {
    if (!values.network.trim()) errors.network = "Network is required.";
    if (!values.contractAddress.trim()) errors.contractAddress = "Contract address is required.";
  }
  return { isValid: Object.keys(errors).length === 0, errors };
}

function toInput(values: AssetFormValues, asset?: BusinessAsset): BusinessAssetInput {
  const isShare = values.holdingType === "percentage";
  const holding = values.holding.trim();
  return {
    name: values.name.trim(),
    category: values.category,
    description: values.description.trim(),
    declared_legal_owner: values.legalOwner.trim() || null,
    ownership_share_bps: isShare ? percentageToBasisPoints(Number(holding)) : null,
    quantity: isShare ? null : holding,
    identifier: values.identifier.trim(),
    estimated_value: values.estimatedValue.trim(),
    currency: values.currency.trim(),
    ledger_type: values.onChain ? "on_chain" : "off_chain",
    network: values.onChain ? values.network.trim() : null,
    contract_address: values.onChain ? values.contractAddress.trim() : null,
    transfer_restrictions: asset?.transfer_restrictions ?? [],
  };
}

interface AssetFormProps {
  /** The asset being edited. Change the component's `key` along with it. */
  asset?: BusinessAsset;
  disabled?: boolean;
  onSubmit: (input: BusinessAssetInput, config: RequestConfig) => Promise<unknown>;
  onCancel?: () => void;
}

export function AssetForm({ asset, disabled, onSubmit, onCancel }: AssetFormProps) {
  const [values, setValues] = useState(() => (asset ? toValues(asset) : EMPTY));
  const form = useValidatedSubmit({
    values,
    validate,
    onSubmit: (current, config) => onSubmit(toInput(current, asset), config),
  });
  const set = (change: Partial<AssetFormValues>) =>
    setValues((current) => ({ ...current, ...change }));

  type TextKey = Exclude<keyof AssetFormValues, "onChain" | "category" | "holdingType">;
  const textInput = (
    key: TextKey,
    label: string,
    options: { required?: boolean; hint?: string; maxLength?: number; inputMode?: "decimal" } = {},
  ) => (
    <FormField label={label} required={options.required} hint={options.hint} error={form.errors[key]}>
      {(props) => (
        <input
          {...props}
          maxLength={options.maxLength}
          inputMode={options.inputMode}
          value={values[key]}
          onBlur={() => form.touch(key)}
          onChange={(event) =>
            set({ [key]: key === "currency" ? event.target.value.toUpperCase() : event.target.value })
          }
        />
      )}
    </FormField>
  );

  return (
    <form
      noValidate
      onSubmit={form.handleSubmit}
      aria-label={asset ? `Edit ${asset.name}` : "Register an asset"}
      className="grid gap-4 rounded-2xl border border-white/10 bg-white/[0.03] p-5 md:grid-cols-2"
    >
      <div className="md:col-span-2 empty:hidden">
        <FormErrorBanner message={form.formError} errors={form.errors} />
      </div>
      {textInput("name", "Asset name", { required: true, maxLength: MAX_NAME_LENGTH })}
      <FormField label="Category" required error={form.errors.category}>
        {(props) => (
          <select
            {...props}
            value={values.category}
            onBlur={() => form.touch("category")}
            onChange={(event) => set({ category: event.target.value as AssetFormValues["category"] })}
          >
            <option value="">Select a category</option>
            {ASSET_CATEGORIES.map((category) => (
              <option key={category} value={category}>
                {ASSET_CATEGORY_LABELS[category]}
              </option>
            ))}
          </select>
        )}
      </FormField>
      <div className="md:col-span-2">
        <FormField label="Description" error={form.errors.description}>
          {(props) => (
            <textarea
              {...props}
              maxLength={MAX_DESCRIPTION_LENGTH}
              value={values.description}
              onBlur={() => form.touch("description")}
              onChange={(event) => set({ description: event.target.value })}
            />
          )}
        </FormField>
      </div>
      {textInput("identifier", "Identification details", {
        required: true,
        maxLength: MAX_IDENTIFIER_LENGTH,
        hint: "Serial number, share certificate, title deed, account or registration reference.",
      })}
      {textInput("legalOwner", "Declared legal owner")}
      <FormField label="Held as" required>
        {(props) => (
          <select
            {...props}
            value={values.holdingType}
            onChange={(event) =>
              set({ holdingType: event.target.value as AssetFormValues["holdingType"], holding: "" })
            }
          >
            <option value="percentage">Ownership percentage</option>
            <option value="quantity">Quantity</option>
          </select>
        )}
      </FormField>
      {textInput("holding", values.holdingType === "percentage" ? "Percentage owned" : "Units held", {
        required: true,
        inputMode: "decimal",
      })}
      {textInput("estimatedValue", "Estimated value", { required: true, inputMode: "decimal" })}
      {textInput("currency", "Currency", {
        required: true,
        maxLength: 12,
        hint: "A currency code, such as USD or XLM.",
      })}
      <label className="flex items-center gap-2 text-sm md:col-span-2">
        <input
          type="checkbox"
          checked={values.onChain}
          onChange={(event) => set({ onChain: event.target.checked })}
        />
        This asset is held on a blockchain
      </label>
      {values.onChain && (
        <>
          {textInput("network", "Network", { required: true, maxLength: 100 })}
          {textInput("contractAddress", "Contract address", { required: true, maxLength: 200 })}
        </>
      )}
      <div className="flex gap-3 md:col-span-2">
        <button
          disabled={disabled || form.isSubmitting || form.isSubmitted}
          className="rounded-lg bg-emerald-500 px-4 py-2 font-semibold text-black disabled:opacity-50"
        >
          {form.isSubmitting ? "Saving…" : asset ? "Save changes" : "Register asset"}
        </button>
        {onCancel && (
          <button type="button" onClick={onCancel} className="rounded-lg border px-4 py-2">
            Cancel edit
          </button>
        )}
      </div>
    </form>
  );
}
