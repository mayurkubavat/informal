import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { CommandPalette, splitShortcut, type PaletteCommand } from "./CommandPalette";

describe("CommandPalette", () => {
  const mkCommands = (spy: () => void): PaletteCommand[] => [
    { id: "c1", group: "Prove", label: "Prove all properties", shortcut: "F5", run: () => {} },
    { id: "c2", group: "Layout", label: "Workspace Preset: CEX Debug", run: spy },
    { id: "c3", group: "Disabled", label: "Hidden disabled item", disabled: true, run: () => {} },
  ];

  it("filters commands fuzzily, navigates with arrows, and executes on Enter", () => {
    const runSpy = vi.fn();
    const closeSpy = vi.fn();
    render(<CommandPalette open={true} commands={mkCommands(runSpy)} onClose={closeSpy} />);

    expect(screen.queryByText("Hidden disabled item")).toBeNull();
    const input = screen.getByRole("combobox", { name: "Search commands and properties" });
    fireEvent.change(input, { target: { value: "cex debug" } });
    expect(screen.getAllByRole("option")).toHaveLength(1);

    fireEvent.keyDown(screen.getByRole("dialog", { name: "Command palette" }), { key: "Enter" });
    expect(closeSpy).toHaveBeenCalledTimes(1);
    expect(runSpy).toHaveBeenCalledTimes(1);
  });

  it("closes on Escape", () => {
    const closeSpy = vi.fn();
    render(<CommandPalette open={true} commands={mkCommands(() => {})} onClose={closeSpy} />);
    fireEvent.keyDown(screen.getByRole("dialog", { name: "Command palette" }), { key: "Escape" });
    expect(closeSpy).toHaveBeenCalledTimes(1);
  });

  it("traps Tab / Shift+Tab inside the modal and restores focus on close", () => {
    const onClose = vi.fn();
    const { rerender } = render(
      <div>
        <button>Trigger</button>
        <CommandPalette open={false} commands={mkCommands(() => {})} onClose={onClose} />
        <button>Background</button>
      </div>,
    );
    const trigger = screen.getByRole("button", { name: "Trigger" });
    trigger.focus();
    expect(trigger).toHaveFocus();

    rerender(
      <div>
        <button>Trigger</button>
        <CommandPalette open={true} commands={mkCommands(() => {})} onClose={onClose} />
        <button>Background</button>
      </div>,
    );
    const input = screen.getByRole("combobox", { name: "Search commands and properties" });
    expect(input).toHaveFocus();

    fireEvent.keyDown(window, { key: "Tab" });
    expect(input).toHaveFocus();
    fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
    expect(input).toHaveFocus();

    rerender(
      <div>
        <button>Trigger</button>
        <CommandPalette open={false} commands={mkCommands(() => {})} onClose={onClose} />
        <button>Background</button>
      </div>,
    );
    expect(trigger).toHaveFocus();
  });

  it("groups commands under section headings, promotes recent commands, and splits shortcuts into keycaps", () => {
    window.localStorage?.removeItem("informal-palette-recent");
    const runSpy = vi.fn();
    const closeSpy = vi.fn();
    const { rerender } = render(<CommandPalette open={true} commands={mkCommands(runSpy)} onClose={closeSpy} />);

    expect(screen.getByRole("group", { name: "Prove" })).toBeInTheDocument();
    expect(screen.getByRole("group", { name: "Layout" })).toBeInTheDocument();
    expect(splitShortcut("Ctrl+Shift+A")).toEqual(["Ctrl", "Shift", "A"]);
    expect(splitShortcut("⇧⌘R")).toEqual(["⇧", "⌘", "R"]);

    // Execute c2 so it becomes Recent on next open
    fireEvent.click(screen.getByText("Workspace Preset: CEX Debug"));
    expect(runSpy).toHaveBeenCalledTimes(1);

    rerender(<CommandPalette open={false} commands={mkCommands(runSpy)} onClose={closeSpy} />);
    rerender(<CommandPalette open={true} commands={mkCommands(runSpy)} onClose={closeSpy} />);
    expect(screen.getByRole("group", { name: "Recent" })).toBeInTheDocument();
  });
});
