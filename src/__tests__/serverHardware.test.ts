import { describe, expect, it } from "vitest";
import { parseHardware } from "../utils/serverHardware";

describe("hardware inventory", () => {
  it("keeps repeated devices, trims values and drops unavailable placeholders", () => {
    expect(parseHardware("@@cpu\r\nmodel= Test CPU\r\nthreads=8\r\n@@board\r\nmodel=To Be Filled By O.E.M.\r\n@@dimm\nmodel=A=B\nslot=DIMM A\n@@dimm\nsize=16 GB\n@@end\nmodel=ignored")).toEqual([
      { kind: "cpu", fields: { model: "Test CPU", threads: "8" } },
      { kind: "dimm", fields: { model: "A=B", slot: "DIMM A" } },
      { kind: "dimm", fields: { size: "16 GB" } },
    ]);
  });

  it("deduplicates NVIDIA PCI devices without losing other graphics cards", () => {
    const devices = parseHardware("@@gpu\nbus=00000000:01:00.0\nmodel=NVIDIA\n@@pci\nbus=0000:01:00.0\nmodel=NVIDIA PCI\n@@pci\nbus=0000:02:00.0\nmodel=AMD");
    expect(devices.map((d) => d.fields.model)).toEqual(["NVIDIA", "AMD"]);
  });

  it("accepts empty and partial snapshots", () => {
    expect(parseHardware("")).toEqual([]);
    expect(parseHardware("@@memory\nbytes=8589934592\n@@board\n@@end")).toEqual([
      { kind: "memory", fields: { bytes: "8589934592" } },
    ]);
  });
});
