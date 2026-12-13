import type { ZxcvbnFactory } from "@zxcvbn-ts/core";
import { useEffect, useMemo, useState } from "react";

export type StrengthLevel = "very_weak" | "weak" | "fair" | "strong" | "very_strong";

const LEVELS: StrengthLevel[] = ["very_weak", "weak", "fair", "strong", "very_strong"];

let loading: Promise<ZxcvbnFactory> | null = null;

/** zxcvbn-ts with its dictionaries, loaded on first use (they are large). */
function loadEstimator(): Promise<ZxcvbnFactory> {
  loading ??= Promise.all([
    import("@zxcvbn-ts/core"),
    import("@zxcvbn-ts/language-common"),
    import("@zxcvbn-ts/language-en"),
  ]).then(
    ([core, common, en]) =>
      new core.ZxcvbnFactory({
        graphs: common.adjacencyGraphs,
        dictionary: { ...common.dictionary, ...en.dictionary },
      }),
  );
  return loading;
}

/**
 * Estimated strength of `passphrase` (zxcvbn score 0–4 as a level), or `null`
 * while it is empty or the estimator is still loading. Only a hint: the hard
 * rule is the minimum length.
 */
export function usePassphraseStrength(passphrase: string): { level: StrengthLevel; score: number } | null {
  const [estimator, setEstimator] = useState<ZxcvbnFactory | null>(null);
  useEffect(() => {
    let live = true;
    void loadEstimator().then((e) => live && setEstimator(e));
    return () => {
      live = false;
    };
  }, []);
  return useMemo(() => {
    if (!estimator || passphrase === "") return null;
    const score = estimator.check(passphrase).score;
    return { score, level: LEVELS[score] ?? "very_weak" };
  }, [estimator, passphrase]);
}
