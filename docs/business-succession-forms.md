# Business Succession forms: validation and error handling

Every Business Succession form uses the same four pieces:

| Piece | Location (under `frontend/`) |
| --- | --- |
| Validation rules and draft types | `app/lib/validation/businessSuccession.ts` |
| Submission, error and duplicate handling | `hooks/useValidatedSubmit.ts` |
| Field label, control and error | `components/ui/FormField.tsx` |
| Form-level error | `components/ui/FormErrorBanner.tsx` |

## Usage

```tsx
const [asset, setAsset] = useState<BusinessAssetDraft>(EMPTY_ASSET);
const form = useValidatedSubmit({
  values: asset,
  validate: validateBusinessAsset,
  onSubmit: (values, config) => apiClient.post(path, toPayload(values), config),
});

<form noValidate onSubmit={form.handleSubmit}>
  <FormErrorBanner message={form.formError} errors={form.errors} />
  <FormField label="Asset name" required error={form.errors.name}>
    {(props) => (
      <input
        {...props}
        value={asset.name}
        onBlur={() => form.touch("name")}
        onChange={(e) => setAsset({ ...asset, name: e.target.value })}
      />
    )}
  </FormField>
  <button disabled={form.isSubmitting || form.isSubmitted}>Save asset</button>
</form>
```

- **Always pass `config` to the API call.** It turns off the client's automatic
  retries, which could otherwise create the same record twice.
- Pass the state object itself as `values`, not a new object built on each render.
- In a wizard, call the hook inside each step's own component, with `onSubmit`
  moving to the next step. Keep the values in the wizard so they survive navigation.
- For a form that can be saved unfinished, use one `useValidatedSubmit` per action
  over the same `values`, as `components/business/BusinessProfileForm.tsx` does with
  `validateBusinessDraft` and `validateBusinessRegistration`.
- `validateSuccessors` and `validateAllocations` take lists. Wrap them so that
  `values` has the matching key, for example
  `validate: (v) => validateSuccessors(v.successors)` with `{ successors }` state.

## API errors

`{ "error": "message" }` is shown as the form-level error. To attach errors to
fields, an endpoint can also return:

```json
{ "error": "Invalid successors", "errors": { "successors.0.wallet_address": "Unknown wallet" } }
```

Keys may be snake_case or camelCase. Bodies of 5xx responses are never shown.
