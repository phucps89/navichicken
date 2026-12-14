import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { ExplainView, readExplain } from "./ExplainView";
import { t } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

const QUERY_PLANNER = JSON.stringify(
  {
    queryPlanner: {
      namespace: "shop.orders",
      winningPlan: { stage: "FETCH", inputStage: { stage: "IXSCAN", indexName: "status_1", keyPattern: { status: 1 } } },
      rejectedPlans: [{ stage: "COLLSCAN" }],
    },
  },
  null,
  2,
);

const EXECUTION_STATS = JSON.stringify(
  {
    queryPlanner: { winningPlan: { stage: "FETCH", inputStage: { stage: "IXSCAN", indexName: "status_1" } } },
    executionStats: {
      nReturned: 3,
      executionTimeMillis: 7,
      totalKeysExamined: 3,
      totalDocsExamined: 3,
      executionStages: {
        stage: "FETCH",
        nReturned: 3,
        executionTimeMillisEstimate: 5,
        inputStage: { stage: "IXSCAN", indexName: "status_1", nReturned: 3, executionTimeMillisEstimate: 1 },
      },
    },
  },
  null,
  2,
);

describe("ExplainView", () => {
  it("ExplainView_shows_winning_plan", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ExplainView text={QUERY_PLANNER} />);
    const tree = screen.getByRole("tree", { name: t("mongo.explain.winning_plan") });
    const items = within(tree).getAllByRole("treeitem");
    // The winning plan only (not the rejected one), root first, with the index each stage uses.
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent("FETCH");
    expect(items[1]).toHaveTextContent("IXSCAN");
    expect(items[1]).toHaveTextContent(t("mongo.explain.index", { name: "status_1" }));
    expect(within(items[0]!).getByRole("group")).toContainElement(items[1]!);
    expect(tree).not.toHaveTextContent("COLLSCAN");
    // Without executionStats there are no counts.
    expect(screen.queryByText(/nReturned/)).toBeNull();

    // The raw explain output, as the server gave it.
    await user.click(screen.getByRole("button", { name: t("mongo.explain.raw") }));
    expect(screen.getByLabelText(t("mongo.explain.raw_output"))).toHaveTextContent('"namespace": "shop.orders"');
    expect(screen.queryByRole("tree")).toBeNull();
    await user.click(screen.getByRole("button", { name: t("mongo.explain.plan") }));
    expect(screen.getByRole("tree")).toBeInTheDocument();
  });

  it("shows nReturned and the times with executionStats", () => {
    renderWithProviders(<ExplainView text={EXECUTION_STATS} />);
    const items = screen.getAllByRole("treeitem");
    expect(items[0]).toHaveTextContent(t("mongo.explain.n_returned", { count: "3" }));
    expect(items[0]).toHaveTextContent(t("mongo.explain.stage_time", { ms: "5" }));
    expect(items[1]).toHaveTextContent(t("mongo.explain.stage_time", { ms: "1" }));
    expect(screen.getByText(t("mongo.explain.total_time", { ms: "7" }))).toBeInTheDocument();
    expect(screen.getByText(t("mongo.explain.total_returned", { count: "3" }))).toBeInTheDocument();
    expect(screen.getByText(t("mongo.explain.docs_examined", { count: "3" }))).toBeInTheDocument();
    expect(screen.getByText(t("mongo.explain.keys_examined", { count: "3" }))).toBeInTheDocument();
  });

  it("reads the slot-based plan, an aggregation's $cursor and a sharded plan", () => {
    const sbe = readExplain(JSON.stringify({ queryPlanner: { winningPlan: { queryPlan: { stage: "COLLSCAN" }, slotBasedPlan: { stages: "…" } } } }));
    expect(sbe?.root).toMatchObject({ stage: "COLLSCAN", children: [] });

    const agg = readExplain(
      JSON.stringify({
        stages: [
          { $cursor: { queryPlanner: { winningPlan: { stage: "PROJECTION_SIMPLE", inputStage: { stage: "COLLSCAN" } } } } },
          { $group: { _id: "$status" }, nReturned: { $numberLong: "2" }, executionTimeMillisEstimate: 1 },
          { $sort: { sortKey: { _id: 1 } } },
        ],
      }),
    );
    expect(agg?.root?.stage).toBe("PROJECTION_SIMPLE");
    expect(agg?.root?.children[0]?.stage).toBe("COLLSCAN");
    expect(agg?.pipeline).toEqual([
      { stage: "$group", nReturned: "2", timeMs: "1" },
      { stage: "$sort", nReturned: null, timeMs: null },
    ]);

    const sharded = readExplain(
      JSON.stringify({ queryPlanner: { winningPlan: { stage: "SHARD_MERGE", shards: [{ shardName: "s0", winningPlan: { stage: "IXSCAN", indexName: "a_1" } }] } } }),
    );
    expect(sharded?.root).toMatchObject({ stage: "SHARD_MERGE", children: [{ stage: "IXSCAN", indexName: "a_1" }] });
  });

  it("an output it cannot read shows the raw text", () => {
    renderWithProviders(<ExplainView text="not json" />);
    expect(screen.getByText(t("mongo.explain.no_plan"))).toBeInTheDocument();
    expect(screen.getByLabelText(t("mongo.explain.raw_output"))).toHaveTextContent("not json");
  });
});
