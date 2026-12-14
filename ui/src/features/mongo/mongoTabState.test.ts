import { describe, expect, it } from "vitest";
import { defaultTabState, type MongoTabState, parseTabState, serializeTabState } from "./mongoTabState";

const orders = { database: "shop", collection: "orders" };

describe("mongoTabState", () => {
  it("mongoTabState_serializes_for_autosave_and_tolerates_garbage", () => {
    const state: MongoTabState = {
      mode: "aggregate",
      target: { database: "shop", collection: "orders.archive" },
      filter: '{status: "paid", note: "tiếng Việt"}',
      projection: "{_id: 0, total: 1}",
      sort: "{createdAt: -1}",
      skip: 20,
      limit: 50,
      pipeline: '[{$match: {total: {$gt: NumberDecimal("0.1")}}}]',
    };
    // Round trip: every field comes back as it was.
    expect(parseTabState(serializeTabState(state), orders)).toEqual(state);
    expect(parseTabState(serializeTabState({ ...state, limit: null }), orders).limit).toBeNull();

    // Defaults: find mode on the fallback target, nothing typed yet.
    const defaults = defaultTabState(orders);
    expect(defaults).toEqual({
      mode: "find",
      target: orders,
      filter: "",
      projection: "",
      sort: "",
      skip: 0,
      limit: null,
      pipeline: "[]",
    });

    // Broken or foreign text never throws: defaults on the fallback target.
    for (const garbage of ["", "{", "null", "42", '"text"', "[]", "[1,2]", "true", "{'a':1}"]) {
      expect(parseTabState(garbage, orders), garbage).toEqual(defaults);
    }

    // A field of the wrong type falls back to its default; the others are kept.
    const mixed = JSON.stringify({
      mode: "mapReduce",
      target: { database: "shop", collection: 7 },
      filter: { a: 1 },
      projection: "{a: 1}",
      sort: null,
      skip: -3,
      limit: 2.5,
      pipeline: 9,
      extra: "ignored",
    });
    expect(parseTabState(mixed, orders)).toEqual({ ...defaults, projection: "{a: 1}" });
    expect(parseTabState(JSON.stringify({ skip: 1e20, limit: -1 }), orders)).toMatchObject({ skip: 0, limit: null });
    expect(parseTabState(JSON.stringify({ skip: 5, limit: 0 }), orders)).toMatchObject({ skip: 5, limit: 0 });
    // A partial state (an older build's) keeps what it has.
    expect(parseTabState(JSON.stringify({ filter: "{x: 1}" }), orders)).toEqual({ ...defaults, filter: "{x: 1}" });
  });
});
