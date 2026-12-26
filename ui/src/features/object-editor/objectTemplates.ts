import type { DataSourceKind, ObjectKind } from "@/ipc/bindings";

interface TemplateContext {
  database: string;
  schema: string | null;
  table?: string;
}

const pgName = (name: string) => `"${name.replaceAll('"', '""')}"`;
const mysqlName = (name: string) => `\`${name.replaceAll("`", "``")}\``;

/**
 * The starting text of a new object. Always a plain `CREATE`, so a new tab
 * never replaces an existing object. The drivers' guard tests check a copy
 * of every text (`objectTemplates.fixtures.json`) against the apply's rules.
 */
export function templateFor(kind: DataSourceKind, objectKind: ObjectKind, ctx: TemplateContext): string {
  const table = ctx.table ?? "table_name";
  if (kind === "Postgres") {
    const schema = pgName(ctx.schema ?? "public");
    const plpgsql = (body: string) => `LANGUAGE plpgsql\nAS $$\nBEGIN\n${body}\nEND;\n$$;\n`;
    switch (objectKind) {
      case "View":
        return `CREATE VIEW ${schema}.new_view AS\nSELECT 1 AS id;\n`;
      case "Procedure":
        return `CREATE PROCEDURE ${schema}.new_procedure(p_value integer)\n${plpgsql("  RAISE NOTICE '%', p_value;")}`;
      case "Function":
        return `CREATE FUNCTION ${schema}.new_function(p_value integer)\nRETURNS integer\n${plpgsql("  RETURN p_value;")}`;
      case "Trigger":
        return `CREATE FUNCTION ${schema}.new_trigger_fn()\nRETURNS trigger\n${plpgsql("  RETURN NEW;")}
CREATE TRIGGER new_trigger\nBEFORE INSERT ON ${schema}.${pgName(table)}\nFOR EACH ROW\nEXECUTE FUNCTION ${schema}.new_trigger_fn();\n`;
    }
  } else {
    switch (objectKind) {
      case "View":
        return "CREATE VIEW new_view AS\nSELECT 1 AS id;\n";
      case "Procedure":
        return "CREATE PROCEDURE new_procedure(IN p_id INT)\nBEGIN\n  SELECT p_id;\nEND\n";
      case "Function":
        return "CREATE FUNCTION new_function(p_value INT)\nRETURNS INT\nDETERMINISTIC\nNO SQL\nBEGIN\n  RETURN p_value;\nEND\n";
      case "Trigger":
        return `CREATE TRIGGER new_trigger\nBEFORE INSERT ON ${mysqlName(table)}\nFOR EACH ROW\nBEGIN\n  -- statements\nEND\n`;
    }
  }
  return "";
}
