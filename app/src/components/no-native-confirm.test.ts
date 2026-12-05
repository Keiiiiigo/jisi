import { describe, expect, it } from "vitest";

const productionSources = import.meta.glob(["../**/*.ts", "../**/*.tsx", "!../**/*.test.ts", "!../**/*.test.tsx"], {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

describe("dangerous action confirmation policy", () => {
  it("keeps browser and WebView native confirm out of production source", () => {
    const forbidden = ["window", "confirm"].join(".");
    const offenders = Object.entries(productionSources)
      .filter(([, source]) => source.includes(forbidden))
      .map(([path]) => path);
    expect(offenders).toEqual([]);
  });
});
