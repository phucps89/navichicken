import type { DataSourceKind } from "@/ipc/bindings";

// A data list mirroring the drivers (`ddl/types.rs` of nc-driver-mysql and
// nc-driver-postgres); Rust `validate_design` stays the authority.
const MYSQL = [
  "tinyint", "tinyint(1)", "smallint", "mediumint", "int", "bigint", "decimal(10,2)", "float", "double", "bit(1)",
  "char(36)", "varchar(255)", "binary(16)", "varbinary(255)",
  "tinytext", "text", "mediumtext", "longtext", "tinyblob", "blob", "mediumblob", "longblob",
  "date", "time", "datetime", "timestamp", "year", "json", "enum('a','b')", "set('a','b')",
  "geometry", "point", "linestring", "polygon", "multipoint", "multilinestring", "multipolygon", "geometrycollection",
];

// No `serial` kinds: the backend refuses them in favour of identity.
const POSTGRES = [
  "smallint", "integer", "bigint", "numeric", "numeric(10,2)", "real", "double precision", "boolean",
  "text", "character varying", "character varying(255)", "character", "bpchar", '"char"', "name", "bytea",
  "date", "time without time zone", "time with time zone", "timestamp without time zone", "timestamp with time zone",
  "interval", "uuid", "json", "jsonb", "xml", "inet", "cidr", "macaddr", "macaddr8", "money", "bit", "bit varying",
  "point", "line", "lseg", "box", "path", "polygon", "circle", "tsvector", "tsquery", "oid",
  "int4range", "int8range", "numrange", "tsrange", "tstzrange", "daterange", "pg_lsn",
];

export function typeSuggestions(kind: DataSourceKind): string[] {
  return kind === "MySql" ? [...MYSQL] : kind === "Postgres" ? [...POSTGRES] : [];
}
