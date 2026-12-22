import { formatAddress } from "@/util/address";

export function SharePicker({
  options,
  selected,
  onChange,
  disabled,
}: {
  options: string[];
  selected: string[];
  onChange: (selected: string[]) => void;
  disabled?: boolean;
}) {
  return (
    <fieldset disabled={disabled} className="space-y-2">
      <legend className="text-xs font-medium text-slate-300">
        Who can view this besides you?
      </legend>
      {options.length === 0 ? (
        <p className="text-xs text-slate-500">
          Only you. This plan has no beneficiary wallets to share with.
        </p>
      ) : (
        options.map((address) => (
          <label
            key={address}
            title={address}
            className="flex items-center gap-2 font-mono text-xs text-slate-300"
          >
            <input
              type="checkbox"
              checked={selected.includes(address)}
              onChange={(event) =>
                onChange(
                  event.target.checked
                    ? [...selected, address]
                    : selected.filter((item) => item !== address),
                )
              }
              className="accent-[#33C5E0]"
            />
            {formatAddress(address)}
          </label>
        ))
      )}
    </fieldset>
  );
}
