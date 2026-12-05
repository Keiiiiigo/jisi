import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import { tauriAgentClient } from "../../src/features/agent/agent-client";

const realShape = {
  serverProtocolVersion: "workbench.v2",
  businessSchemaVersion: 8,
  catalog: {
    revision: "2026-09-05.idea-images-v1",
    digest: "abc",
    publishedAtMs: 1_788_100_000_000,
    total: 96,
    available: 92,
    read: 35,
    write: 57,
  },
  control: {
    locked: false,
    policyVersion: 3,
    serverNowMs: 1_800_000_000_000,
    credentials: [],
    recentAudit: [],
    unknownOperations: [],
    clientCheck: null,
  },
};

describe("AgentDiagnosticsV2 runtime adapter", () => {
  beforeEach(() => invoke.mockReset());

  it("accepts the real nested Rust DTO without flattening control", async () => {
    invoke.mockResolvedValue(realShape);
    await expect(tauriAgentClient.snapshot()).resolves.toEqual(realShape);
    expect(invoke).toHaveBeenCalledWith("agent_control_snapshot");
  });

  it.each([
    ["missing control", { ...realShape, control: undefined }],
    ["malformed credentials", { ...realShape, control: { ...realShape.control, credentials: null } }],
    ["malformed catalog", { ...realShape, catalog: { ...realShape.catalog, total: "96" } }],
    ["legacy protocol", { ...realShape, serverProtocolVersion: "workbench.v1" }],
    [
      "unknown client status",
      {
        ...realShape,
        control: {
          ...realShape.control,
          clientCheck: { credentialId: "c1", checkedAtMs: 1, status: "healthy_but_unknown", errorCode: null },
        },
      },
    ],
    ["negative catalog count", { ...realShape, catalog: { ...realShape.catalog, read: -1 } }],
    [
      "inconsistent catalog count",
      { ...realShape, catalog: { ...realShape.catalog, total: 2, available: 2, read: 1, write: 99 } },
    ],
    ["unsafe catalog count", { ...realShape, catalog: { ...realShape.catalog, total: Number.MAX_SAFE_INTEGER + 1 } }],
  ])("rejects %s instead of fabricating empty healthy state", async (_label, payload) => {
    invoke.mockResolvedValue(payload);
    await expect(tauriAgentClient.snapshot()).rejects.toMatchObject({ code: "invalid_response" });
  });
});
