import type { BusinessAsset } from "./api/businessAssets";
import { ASSET_CATEGORIES, type AssetCategory } from "./validation/businessSuccession";

export const ASSET_CATEGORY_LABELS: Record<AssetCategory, string> = {
  company_shares: "Company shares",
  funds: "Funds",
  digital_assets: "Digital assets",
  equipment: "Equipment",
  property: "Property interests",
  intellectual_property: "Intellectual property rights",
};

export function isAssetCategory(value: string): value is AssetCategory {
  return ASSET_CATEGORIES.some((category) => category === value);
}

export function categoryLabel(category: string): string {
  return isAssetCategory(category) ? ASSET_CATEGORY_LABELS[category] : category;
}

/** Works on the text so that large amounts are not rounded. */
export function trimDecimal(value: string): string {
  return value.includes(".") ? value.replace(/\.?0+$/, "") : value;
}

const groupThousands = (value: string) => {
  const [whole, fraction] = value.split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+$)/g, ",");
  return fraction ? `${grouped}.${fraction}` : grouped;
};

export function valueLabel(asset: Pick<BusinessAsset, "estimated_value" | "currency">): string {
  return asset.estimated_value
    ? `${groupThousands(asset.estimated_value)} ${asset.currency ?? ""}`.trim()
    : "Value not provided";
}

export function holdingLabel(
  asset: Pick<BusinessAsset, "ownership_share_bps" | "quantity">,
): string {
  if (asset.quantity) return `${groupThousands(trimDecimal(asset.quantity))} units`;
  if (asset.ownership_share_bps != null) return `${asset.ownership_share_bps / 100}% owned`;
  return "Ownership not declared";
}
