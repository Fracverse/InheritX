import type { BusinessAsset } from "@/app/lib/api/businessAssets";
import { categoryLabel, holdingLabel, valueLabel } from "@/app/lib/businessAssetDisplay";
import type { SuccessorFields } from "./SuccessorForm";

interface PlanReviewProps {
  businessName: string;
  assets: BusinessAsset[];
  successors: (SuccessorFields & { allocation: number })[];
}

/** The business, assets and successors part of the review step. */
export function PlanReview({ businessName, assets, successors }: PlanReviewProps) {
  return (
    <>
      <p>Business: {businessName}</p>
      <h3 className="font-medium">Assets ({assets.length})</h3>
      <ul aria-label="Assets in this plan" className="list-disc pl-5">
        {assets.map((asset) => (
          <li key={asset.id}>
            {asset.name}: {categoryLabel(asset.category)}, {holdingLabel(asset)}, {valueLabel(asset)}
          </li>
        ))}
      </ul>
      <h3 className="font-medium">Successors ({successors.length})</h3>
      <ul aria-label="Successors in this plan" className="list-disc pl-5">
        {successors.map((successor) => (
          <li key={successor.email}>
            {successor.name} ({successor.allocation}% by default), {successor.relationship}, {successor.email},{" "}
            {successor.wallet ? `wallet ${successor.wallet}` : "no wallet provided"}
          </li>
        ))}
      </ul>
    </>
  );
}
