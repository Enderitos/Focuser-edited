import { invoke } from "@tauri-apps/api/core";
import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { WebsiteOverride } from "./website-override";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isTauri: () => true,
}));

beforeEach(() => vi.mocked(invoke).mockReset());

it("preselects a single suggestion, then requires confirmation and a correct answer before duration", async () => {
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
  expect(await screen.findByLabelText("Website or full address")).toHaveValue("example.com");
  expect(invoke).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole("button", { name: "Confirm website" }));
  expect(invoke).toHaveBeenLastCalledWith("website_override", {
    request: { url: "https://example.com/", action: "question" },
  });
  const answer = await screen.findByLabelText("Why open this?");
  fireEvent.change(answer, { target: { value: "wrong" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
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
