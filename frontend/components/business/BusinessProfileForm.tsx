"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { CheckCircle2, Loader2 } from "lucide-react";
import { useWallet } from "@/context/WalletContext";
import { FormErrorBanner } from "@/components/ui/FormErrorBanner";
import { FormField } from "@/components/ui/FormField";
import { useValidatedSubmit } from "@/hooks/useValidatedSubmit";
import { getPlans } from "@/lib/api/dataSource";
import {
  MAX_REGISTRATION_DOCUMENTS,
  saveBusiness,
  type BusinessProfile,
} from "@/app/lib/api/businesses";
import { COUNTRIES, toCountryCode } from "@/app/lib/countries";
import {
  validateBusinessDraft,
  validateBusinessRegistration,
  type BusinessRegistrationDraft,
} from "@/app/lib/validation/businessSuccession";
import { DocumentUploader, type UploadedDocument } from "./DocumentUploader";
import { primaryButton, secondaryButton } from "./StateViews";

interface FormValues extends BusinessRegistrationDraft {
  logo: UploadedDocument | null;
  /** Logos set before uploads existed are plain links. */
  logoUrl: string;
  registrationDocuments: UploadedDocument[];
  planIds: string[];
}

interface PlanOption {
  id: string;
  label: string;
}

const EMPTY: FormValues = {
  name: "",
  ownerName: "",
  description: "",
  industry: "",
  registrationNumber: "",
  country: "",
  address: "",
  website: "",
  logo: null,
  logoUrl: "",
  registrationDocuments: [],
  planIds: [],
};

const linkedPlans = (business: BusinessProfile | null) =>
  (business?.plans ?? []).filter((plan) => plan.kind === "inheritance");

function toFormValues(business: BusinessProfile): FormValues {
  return {
    name: business.name,
    ownerName: business.owner_name,
    description: business.description,
    industry: business.industry,
    registrationNumber: business.registration_number,
    country: toCountryCode(business.country),
    address: business.address,
    website: business.website,
    logo: business.logo_document_id
      ? { id: business.logo_document_id, filename: "Current logo" }
      : null,
    logoUrl: business.logo_url,
    registrationDocuments: business.documents.map(({ id, filename }) => ({ id, filename })),
    planIds: linkedPlans(business).map((plan) => plan.id),
  };
}

interface BusinessProfileFormProps {
  /** The profile being edited, or null to register a new business. */
  business: BusinessProfile | null;
  /** Called with the id once a new profile has first been stored. */
  onCreated: (id: string) => void;
}

export function BusinessProfileForm({ business, onCreated }: BusinessProfileFormProps) {
  const { address, signMessage } = useWallet();
  const router = useRouter();
  const [values, setValues] = useState<FormValues>(() =>
    business ? toFormValues(business) : EMPTY,
  );
  const [savedId, setSavedId] = useState(business?.id ?? null);
  const [lastAction, setLastAction] = useState<"draft" | "pending">("pending");
  const [uploading, setUploading] = useState({ logo: false, documents: false });
  const [plans, setPlans] = useState<{ options: PlanOption[]; failed: boolean } | null>(null);

  // Only the owner's name can be changed, and only by the owner.
  const isOwner = !business || business.your_role === "owner";

  useEffect(() => {
    if (!address) return;
    let cancelled = false;
    getPlans(address)
      .then((own) => {
        if (cancelled) return;
        setPlans({
          failed: false,
          options: own.map((plan) => ({
            id: String(plan.id),
            label: plan.title || `${plan.token_address ?? "USDC"} plan`,
          })),
        });
      })
      .catch(() => {
        if (!cancelled) setPlans({ failed: true, options: [] });
      });
    return () => {
      cancelled = true;
    };
  }, [address]);

  const save = async (status: "draft" | "pending") => {
    if (!address) throw new Error("Connect your wallet to save this business profile.");
    const id = await saveBusiness(
      { address, signMessage },
      {
        name: values.name.trim(),
        owner_name: values.ownerName.trim(),
        description: values.description.trim(),
        industry: values.industry.trim(),
        registration_number: values.registrationNumber.trim(),
        country: values.country,
        address: values.address.trim(),
        website: values.website.trim(),
        logo_url: values.logoUrl,
        logo_document_id: values.logo?.id ?? null,
        registration_documents: values.registrationDocuments.map((document) => document.id),
        plan_ids: values.planIds,
        status,
      },
      savedId,
    );
    if (!savedId) {
      setSavedId(id);
      onCreated(id);
    }
    if (status === "pending") router.push(`/asset-owner/businesses/${encodeURIComponent(id)}`);
  };

  // A collaborator cannot supply a missing owner name, so it is not asked of them.
  const submission = useValidatedSubmit({
    values,
    validate: (current) =>
      validateBusinessRegistration(isOwner ? current : { ...current, ownerName: "Owner" }),
    onSubmit: () => save("pending"),
  });
  const drafting = useValidatedSubmit({
    values,
    validate: validateBusinessDraft,
    onSubmit: () => save("draft"),
  });
  const active = lastAction === "draft" ? drafting : submission;
  const { errors } = active;

  const saving = submission.isSubmitting || drafting.isSubmitting;
  const busy = saving || uploading.logo || uploading.documents;
  const draftSaved = lastAction === "draft" && drafting.isSubmitted;

  const set = <K extends keyof FormValues>(key: K, value: FormValues[K]) =>
    setValues((current) => ({ ...current, [key]: value }));
  const touch = (key: string) => {
    submission.touch(key);
    drafting.touch(key);
  };
  const text = (key: keyof BusinessRegistrationDraft) => ({
    value: values[key],
    onBlur: () => touch(key),
    onChange: (event: { target: { value: string } }) => set(key, event.target.value),
  });

  const ownIds = new Set(plans?.options.map((plan) => plan.id));
  const planOptions = [
    ...(plans?.options ?? []),
    // Linked by another member: kept unless it is unticked here.
    ...linkedPlans(business)
      .filter((plan) => !ownIds.has(plan.id))
      .map((plan) => ({ id: plan.id, label: "Linked inheritance plan" })),
  ];

  return (
    <form
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        if (busy) return;
        setLastAction("pending");
        void submission.handleSubmit();
      }}
      className="space-y-5 rounded-2xl border border-white/10 bg-white/[0.03] p-5"
    >
      <FormErrorBanner message={active.formError} errors={errors} />

      <div className="grid gap-4 sm:grid-cols-2">
        <FormField label="Business name" required error={errors.name}>
          {(props) => <input {...props} {...text("name")} autoComplete="organization" />}
        </FormField>
        {isOwner && (
          <FormField label="Owner name" required error={errors.ownerName}>
            {(props) => <input {...props} {...text("ownerName")} autoComplete="name" />}
          </FormField>
        )}
        <FormField label="Industry" required error={errors.industry}>
          {(props) => <input {...props} {...text("industry")} />}
        </FormField>
        <FormField label="Registration number" required error={errors.registrationNumber}>
          {(props) => <input {...props} {...text("registrationNumber")} />}
        </FormField>
        <FormField label="Country of registration" required error={errors.country}>
          {(props) => (
            <select {...props} {...text("country")}>
              <option value="">Select a country</option>
              {COUNTRIES.map(({ code, name }) => (
                <option key={code} value={code}>
                  {name}
                </option>
              ))}
            </select>
          )}
        </FormField>
        <FormField label="Website" error={errors.website} hint="For example https://example.com">
          {(props) => <input {...props} {...text("website")} type="url" />}
        </FormField>
        <div className="sm:col-span-2">
          <FormField label="Business address" required error={errors.address}>
            {(props) => <input {...props} {...text("address")} autoComplete="street-address" />}
          </FormField>
        </div>
        <div className="sm:col-span-2">
          <FormField label="Description" error={errors.description}>
            {(props) => <textarea {...props} {...text("description")} rows={4} />}
          </FormField>
        </div>
      </div>

      <DocumentUploader
        kind="logo"
        label="Business logo"
        hint="A PNG or JPEG image up to 10 MiB. Logos are not private."
        max={1}
        documents={
          values.logo
            ? [values.logo]
            : values.logoUrl
              ? [{ id: values.logoUrl, filename: "Current logo" }]
              : []
        }
        error={errors.logoDocumentId ?? errors.logoUrl}
        onUploaded={(logo) => setValues((current) => ({ ...current, logo, logoUrl: "" }))}
        onRemove={() => setValues((current) => ({ ...current, logo: null, logoUrl: "" }))}
        onBusyChange={(logo) => setUploading((current) => ({ ...current, logo }))}
      />
      <DocumentUploader
        kind="registration"
        label="Registration documents"
        hint={`Up to ${MAX_REGISTRATION_DOCUMENTS} PDF, PNG or JPEG files of up to 10 MiB. Only members of this business can open them.`}
        max={MAX_REGISTRATION_DOCUMENTS}
        documents={values.registrationDocuments}
        error={errors.registrationDocuments}
        onUploaded={(document) =>
          setValues((current) => ({
            ...current,
            registrationDocuments: [...current.registrationDocuments, document],
          }))
        }
        onRemove={(id) =>
          setValues((current) => ({
            ...current,
            registrationDocuments: current.registrationDocuments.filter((item) => item.id !== id),
          }))
        }
        onBusyChange={(documents) => setUploading((current) => ({ ...current, documents }))}
      />

      <fieldset className="min-w-0 rounded-xl border border-white/10 p-4">
        <legend className="px-1 text-sm font-semibold text-white">Linked inheritance plans</legend>
        <p className="text-xs text-slate-500">
          Show your existing inheritance plans on this profile. Succession plans created for this
          business appear on it automatically.
        </p>
        {plans?.failed && (
          <p role="status" className="mt-2 text-xs text-yellow-300">
            Your plans could not be loaded. Plans that are already linked stay linked.
          </p>
        )}
        {planOptions.length > 0 ? (
          <div className="mt-3 grid gap-2 sm:grid-cols-2">
            {planOptions.map((plan) => (
              <label
                key={plan.id}
                className="flex items-center gap-2 rounded-lg border border-white/10 p-3 text-xs text-slate-300"
              >
                <input
                  type="checkbox"
                  checked={values.planIds.includes(plan.id)}
                  onChange={(event) =>
                    set(
                      "planIds",
                      event.target.checked
                        ? [...values.planIds, plan.id]
                        : values.planIds.filter((id) => id !== plan.id),
                    )
                  }
                />
                <span>{plan.label}</span>
              </label>
            ))}
          </div>
        ) : (
          plans &&
          !plans.failed && <p className="mt-2 text-xs text-slate-500">You have no plans to link.</p>
        )}
      </fieldset>

      {draftSaved && savedId && (
        <p
          role="status"
          className="flex flex-wrap items-center gap-2 rounded-xl border border-emerald-500/20 bg-emerald-500/5 px-4 py-3 text-xs text-emerald-300"
        >
          <CheckCircle2 size={14} aria-hidden="true" />
          Draft saved. You can come back to it at any time.
          <Link className="underline" href={`/asset-owner/businesses/${encodeURIComponent(savedId)}`}>
            View profile
          </Link>
        </p>
      )}

      <div className="flex flex-wrap items-center justify-end gap-3">
        {(uploading.logo || uploading.documents) && (
          <p className="text-xs text-slate-400">You can save once the uploads finish.</p>
        )}
        {business?.status !== "verified" && (
          <button
            type="button"
            disabled={busy || draftSaved}
            onClick={() => {
              setLastAction("draft");
              void drafting.handleSubmit();
            }}
            className={secondaryButton}
          >
            {drafting.isSubmitting && <Loader2 size={15} aria-hidden="true" className="animate-spin" />}
            Save draft
          </button>
        )}
        <button type="submit" disabled={busy} className={primaryButton}>
          {submission.isSubmitting && <Loader2 size={15} aria-hidden="true" className="animate-spin" />}
          Submit for verification
        </button>
      </div>
    </form>
  );
}
