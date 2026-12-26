import { describe, expect, it } from "vitest";
import { typeSuggestions } from "./typeSuggestions";

// Copied from `ColumnType::parse` (`count_fits`) in
// crates/nc-driver-mysql/src/ddl/types.rs: type name -> allowed argument counts.
const MYSQL: Record<string, number[]> = {
  tinyint: [0, 1], smallint: [0, 1], mediumint: [0, 1], int: [0, 1], bigint: [0, 1],
  decimal: [2], float: [0, 2], double: [0, 2],
  bit: [1], char: [1], varchar: [1], binary: [1], varbinary: [1],
  time: [0, 1], datetime: [0, 1], timestamp: [0, 1],
  enum: [1, 2], set: [1, 2], // one or more
  tinytext: [0], text: [0], mediumtext: [0], longtext: [0],
  tinyblob: [0], blob: [0], mediumblob: [0], longblob: [0],
  geometry: [0], point: [0], linestring: [0], polygon: [0],
  multipoint: [0], multilinestring: [0], multipolygon: [0], geometrycollection: [0],
  date: [0], year: [0], json: [0],
};

// Copied from `BUILT_IN_TYPES` in crates/nc-driver-postgres/src/ddl/types.rs.
const POSTGRES = [
  "smallint", "integer", "bigint", "numeric", "real", "double precision", "boolean", "text",
  "character varying", "character", "bpchar", '"char"', "name", "bytea", "date",
  "time without time zone", "time with time zone", "timestamp without time zone",
  "timestamp with time zone", "interval", "uuid", "json", "jsonb", "xml", "inet", "cidr",
  "macaddr", "macaddr8", "money", "bit", "bit varying", "point", "line", "lseg", "box", "path",
  "polygon", "circle", "tsvector", "tsquery", "oid", "int4range", "int8range", "numrange",
  "tsrange", "tstzrange", "daterange", "pg_lsn",
];

const split = (t: string) => {
  const [, base, args] = /^([^(]+?)(?:\((.*)\))?$/.exec(t)!;
  return { base: base!, count: args ? args.split(",").length : 0 };
};

describe("typeSuggestions", () => {
  it("typeSuggestions_differ_per_engine", () => {
    expect(typeSuggestions("MySql")).toContain("varchar(255)");
    expect(typeSuggestions("Postgres")).toContain("uuid");
    expect(typeSuggestions("Postgres")).not.toEqual(typeSuggestions("MySql"));
    expect(typeSuggestions("Redis")).toEqual([]);
  });

  it("every MySQL suggestion is in the driver's list", () => {
    for (const t of typeSuggestions("MySql")) {
      const { base, count } = split(t);
      expect(MYSQL[base], t).toContain(count);
    }
  });

  it("every PostgreSQL suggestion is in the driver's list, serial left out", () => {
    for (const t of typeSuggestions("Postgres")) {
      expect(POSTGRES, t).toContain(split(t).base);
      expect(t).not.toMatch(/serial/);
    }
  });
});
