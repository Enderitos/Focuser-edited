import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { UpdateCheck } from "./update-check";

const { useUpdate, mutate } = vi.hoisted(() => ({ useUpdate: vi.fn(), mutate: vi.fn() }));
vi.mock("@/lib/updates", () => ({ useUpdate, useInstallUpdate: () => ({ mutate }) }));
vi.mock("@/lib/native", () => ({ isTauri: () => true }));

it("shows the administrator installation requirement without an install action", () => {
  useUpdate.mockReturnValue({ data: { available: true, version: "0.12.0", manualInstall: true } });
  render(<UpdateCheck />);
  expect(screen.getByText(/verified Focuser Machine installer/)).toBeVisible();
  expect(screen.queryByRole("button")).toBeNull();
  expect(mutate).not.toHaveBeenCalled();
});

it("retains the built-in install action on platforms that support it", () => {
  useUpdate.mockReturnValue({ data: { available: true } });
  render(<UpdateCheck />);
  expect(screen.getByRole("button", { name: /install/i })).toBeEnabled();
});
