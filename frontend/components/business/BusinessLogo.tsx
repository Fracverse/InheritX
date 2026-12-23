"use client";

import { useState } from "react";
import { Building2 } from "lucide-react";
import { businessLogoUrl, type BusinessLogoSource } from "@/app/lib/api/businesses";

/** Decorative: the business name is always shown next to it. */
export function BusinessLogo({ business }: { business: BusinessLogoSource }) {
  const url = businessLogoUrl(business);
  const [brokenUrl, setBrokenUrl] = useState<string | null>(null);

  return (
    <span className="flex h-11 w-11 shrink-0 items-center justify-center overflow-hidden rounded-xl bg-[#33C5E0]/10 text-[#33C5E0]">
      {url && url !== brokenUrl ? (
        // The host is only known at runtime, so next/image cannot optimise it.
        // eslint-disable-next-line @next/next/no-img-element
        <img src={url} alt="" className="h-full w-full object-cover" onError={() => setBrokenUrl(url)} />
      ) : (
        <Building2 size={20} aria-hidden="true" />
      )}
    </span>
  );
}
