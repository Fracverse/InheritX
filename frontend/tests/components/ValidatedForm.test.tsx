import { useState } from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { delay, http, HttpResponse } from "msw";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiClient } from "@/app/lib/api/client";
import {
  validateSuccessors,
  type SuccessorDraft,
} from "@/app/lib/validation/businessSuccession";
import { FormErrorBanner } from "@/components/ui/FormErrorBanner";
import { FormField } from "@/components/ui/FormField";
import { useValidatedSubmit } from "@/hooks/useValidatedSubmit";
import { server } from "../mocks/server";

const URL = "http://localhost:8080/api/test-successors";
const VALID: SuccessorDraft = {
  name: "Bola",
  email: "bola@example.com",
  walletAddress: "",
  relationship: "Partner",
};

let client: ApiClient;

/** A minimal form wired the way docs/business-succession-forms.md describes. */
function SuccessorForm({ initial = VALID }: { initial?: SuccessorDraft }) {
  const [values, setValues] = useState({ successors: [initial] });
  const form = useValidatedSubmit({
    values,
    validate: (v) => validateSuccessors(v.successors),
    onSubmit: (v, config) => client.post("/api/test-successors", v, config),
  });
  const successor = values.successors[0];

  return (
    <form noValidate onSubmit={form.handleSubmit}>
      <FormErrorBanner message={form.formError} errors={form.errors} />
      {(["name", "email"] as const).map((field) => (
        <FormField
          key={field}
          label={field}
          required
          error={form.errors[`successors.0.${field}`]}
        >
          {(props) => (
            <input
              {...props}
              value={successor[field]}
              onBlur={() => form.touch(`successors.0.${field}`)}
              onChange={(e) =>
                setValues({ successors: [{ ...successor, [field]: e.target.value }] })
              }
            />
          )}
        </FormField>
      ))}
      <button disabled={form.isSubmitting || form.isSubmitted}>
        {form.isSubmitted ? "Saved" : "Save"}
      </button>
    </form>
  );
}

function respondWith(respond: () => Response | Promise<Response>) {
  const handler = vi.fn(respond);
  server.use(http.post(URL, handler));
  return handler;
}

const email = () => screen.getByLabelText(/email/) as HTMLInputElement;
const save = () => fireEvent.click(screen.getByRole("button"));

beforeEach(() => {
  client = new ApiClient("http://localhost:8080", () => null);
});

describe("validated form submission", () => {
  it("does not send invalid values and shows errors on their fields", () => {
    const handler = respondWith(() => HttpResponse.json({}));
    render(<SuccessorForm initial={{ ...VALID, email: "nope" }} />);
    expect(email()).not.toHaveAttribute("aria-invalid");

    save();

    expect(email()).toHaveAttribute("aria-invalid", "true");
    expect(email()).toHaveAccessibleDescription("Enter a valid email address.");
    expect(screen.getByRole("alert")).toHaveTextContent("Enter a valid email address.");
    expect(handler).not.toHaveBeenCalled();
  });

  it("shows an error for a field once it has been visited", () => {
    render(<SuccessorForm initial={{ ...VALID, name: "", email: "" }} />);
    fireEvent.blur(email());
    expect(email()).toHaveAttribute("aria-invalid", "true");
    expect(screen.getByLabelText(/name/)).not.toHaveAttribute("aria-invalid");
  });

  it("sends one request for repeated submits and blocks resubmission until edited", async () => {
    const handler = respondWith(async () => {
      await delay(20);
      return HttpResponse.json({ status: "ok" });
    });
    const { container } = render(<SuccessorForm />);
    const form = container.querySelector("form")!;

    // Both events land before React re-renders, so `disabled` cannot help.
    act(() => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(await screen.findByText("Saved")).toBeDisabled();
    fireEvent.submit(form);
    expect(handler).toHaveBeenCalledTimes(1);

    fireEvent.change(email(), { target: { value: "new@example.com" } });
    expect(screen.getByText("Save")).toBeEnabled();
  });

  it("maps API field errors to fields until the value is edited", async () => {
    respondWith(() =>
      HttpResponse.json(
        {
          error: "Invalid successors",
          errors: {
            "successors.0.email": ["Already invited"],
            "successors.0.wallet_address": "Unknown wallet",
          },
        },
        { status: 422 },
      ),
    );
    render(<SuccessorForm />);
    save();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Invalid successors");
    // This form has no wallet input, so the banner is the only place to see it.
    expect(alert).toHaveTextContent("Unknown wallet");
    expect(email()).toHaveAccessibleDescription("Already invited");

    fireEvent.change(email(), { target: { value: "new@example.com" } });
    expect(email()).not.toHaveAttribute("aria-invalid");
    expect(screen.getByRole("button")).toBeEnabled();
  });

  it("keeps values after a network failure and can be retried", async () => {
    const failing = respondWith(() => HttpResponse.error());
    render(<SuccessorForm />);
    fireEvent.change(email(), { target: { value: "typed@example.com" } });
    save();

    expect(await screen.findByRole("alert")).toHaveTextContent("Could not reach the server");
    expect(failing).toHaveBeenCalledTimes(1);
    expect(email().value).toBe("typed@example.com");

    respondWith(() => HttpResponse.json({ status: "ok" }));
    save();
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("does not auto-retry or expose details of a server error", async () => {
    const handler = respondWith(() =>
      HttpResponse.json({ error: "Database query failed: secret" }, { status: 500 }),
    );
    render(<SuccessorForm />);
    save();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("could not process your submission");
    expect(alert).not.toHaveTextContent("secret");
    expect(handler).toHaveBeenCalledTimes(1);
  });

  it("warns that a timed-out submission may have been received", async () => {
    respondWith(async () => {
      await delay(200);
      return HttpResponse.json({});
    });
    client.setDefaultTimeout(10);
    render(<SuccessorForm />);
    save();
    expect(await screen.findByRole("alert")).toHaveTextContent("may still have been received");
  });

  it("does not report a declined wallet signature as a network failure", async () => {
    const handler = respondWith(() => HttpResponse.json({}));
    client.setSignatureAuth({
      publicKey: "00",
      sign: () => Promise.reject(new Error("User declined to sign")),
    });
    render(<SuccessorForm />);
    save();
    await waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("User declined to sign"),
    );
    expect(handler).not.toHaveBeenCalled();
  });
});
