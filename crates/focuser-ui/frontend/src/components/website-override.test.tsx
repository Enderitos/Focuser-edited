import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { StrictMode } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { WebsiteOverride } from "./website-override";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isTauri: () => true,
}));

beforeEach(() => vi.mocked(invoke).mockReset());

it("requires a site choice and a verified answer, showing visible word progress as the user types", async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce(["example.com"])
    .mockResolvedValueOnce({
      status: "question",
      question: "Why open this?",
      list_name: "Focus",
      list_id: "list",
    })
    .mockResolvedValueOnce({ status: "incorrect_answer" })
    .mockResolvedValueOnce({ status: "verified", ticket: "verified" })
    .mockResolvedValueOnce({ status: "granted" });
  render(<WebsiteOverride />);
  expect(await screen.findByLabelText("Website or full address")).toHaveValue("");
  expect(invoke).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole("button", { name: "example.com" }));
  expect(invoke).toHaveBeenLastCalledWith("website_override", {
    request: { url: "https://example.com/", action: "question" },
  });
  const answer = await screen.findByLabelText("Your answer");
  expect(answer).toHaveAttribute("type", "text");
  const dialog = within(screen.getByRole("dialog"));
  const why = dialog.getByText("Why", { exact: true });
  const open = dialog.getByText("open", { exact: true });
  fireEvent.change(answer, { target: { value: "why op" } });
  expect(why).toHaveClass("text-success");
  expect(open).not.toHaveClass("text-success");
  fireEvent.change(answer, { target: { value: "Why open this?" } });
  expect(open).toHaveClass("text-success");
  expect(invoke).toHaveBeenCalledTimes(2);
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  expect(invoke).toHaveBeenLastCalledWith("website_override", {
    request: {
      url: "https://example.com/",
      action: "answer",
      list_id: "list",
      answer: "Why open this?",
    },
  });
  expect(await screen.findByRole("alert")).toHaveTextContent("That answer does not match");
  expect(screen.queryByLabelText("Duration in minutes")).toBeNull();
  fireEvent.change(answer, { target: { value: "Correct" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  const duration = await screen.findByLabelText("Duration in minutes");
  fireEvent.change(duration, { target: { value: "900719925474099999" } });
  fireEvent.click(screen.getByRole("button", { name: "Start override" }));
  expect(invoke).toHaveBeenLastCalledWith("website_override", {
    request: {
      url: "https://example.com/",
      action: "grant",
      list_id: "list",
      ticket: "verified",
      minutes: "900719925474099999",
    },
  });
  expect(await screen.findByRole("status")).toHaveTextContent("Override granted");
});

it("leaves the field empty for several suggestions and accepts a specific address", async () => {
  vi.mocked(invoke).mockResolvedValueOnce(["one.test", "two.test"]);
  vi.mocked(invoke).mockResolvedValueOnce({ status: "unavailable" });
  render(<WebsiteOverride />);
  const website = await screen.findByLabelText("Website or full address");
  expect(website).toHaveValue("");
  fireEvent.change(website, { target: { value: "two.test/watch?v=42" } });
  fireEvent.click(screen.getByRole("button", { name: "Confirm website" }));
  expect(invoke).toHaveBeenLastCalledWith("website_override", {
    request: { url: "https://two.test/watch?v=42", action: "question" },
  });
  expect(await screen.findByRole("alert")).toHaveTextContent("no eligible override");
});

it("opens manual entry when the browser request arrives without a recent candidate", async () => {
  vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce([]);
  render(<WebsiteOverride />);
  expect(invoke).not.toHaveBeenCalled();
  await act(async () => {});
  expect(screen.queryByRole("dialog")).toBeNull();
  const subscribed = vi.mocked(listen).mock.lastCall?.[1];
  act(() => subscribed?.({ event: "website-override-offer", id: 1, payload: null }));
  expect(await screen.findByLabelText("Website or full address")).toHaveValue("");
  expect(invoke).toHaveBeenCalledTimes(2);
});

it("does not consume the pending offer through a listener that Strict Mode has cleaned up", async () => {
  vi.mocked(invoke).mockResolvedValueOnce([]);
  render(
    <StrictMode>
      <WebsiteOverride />
    </StrictMode>,
  );
  expect(await screen.findByLabelText("Website or full address")).toBeVisible();
  expect(invoke).toHaveBeenCalledTimes(1);
});
