import { GridCellKind } from "@glideapps/glide-data-grid";
import { describe, expect, it } from "vitest";
import type { IpcValue } from "@/ipc/bindings";
import { NULL_TEXT_COLOR, qualifiedName, rowsToInsert, rowsToTsv, toGridCell, toSqlLiteral } from "./cellContent";

describe("cellContent", () => {
  it("toGridCell_preview_variants", () => {
    const text = toGridCell({ t: "text_preview", v: { preview: "abc", len: 70000 } });
    expect(text.kind).toBe(GridCellKind.Text);
    if (text.kind !== GridCellKind.Text) throw new Error("text cell");
    expect(text.displayData).toBe("abc… (70000 B)");
    // Never edited in place: it is not the whole value.
    expect(text.readonly).toBe(true);
    expect(text.allowOverlay).toBe(false);

    const bytes = toGridCell({ t: "bytes_preview", v: { hex: "dead", len: 5000 } }, { lengthLabel: (n) => `${n} bytes` });
    if (bytes.kind !== GridCellKind.Text) throw new Error("text cell");
    expect(bytes.displayData).toBe("0xdead… (5000 bytes)");
    expect(bytes.readonly).toBe(true);

    const nul = toGridCell({ t: "null" }, { editable: true });
    if (nul.kind !== GridCellKind.Text) throw new Error("text cell");
    expect(nul.displayData).toBe("NULL");
    expect(nul.data).toBe("");
    expect(nul.themeOverride?.textDark).toBe(NULL_TEXT_COLOR);
    expect(nul.readonly).toBe(false);

    const bool = toGridCell({ t: "bool", v: true }, { editable: true });
    expect(bool).toMatchObject({ kind: GridCellKind.Boolean, data: true, readonly: true, allowOverlay: false });

    const json = toGridCell({ t: "json", v: '{"a":1}' });
    expect(json).toMatchObject({ kind: GridCellKind.Text, displayData: '{"a":1}', data: '{"a":1}', readonly: true });

    const num = toGridCell({ t: "int", v: 42 }, { editable: true });
    expect(num).toMatchObject({ kind: GridCellKind.Text, data: "42", contentAlign: "right", readonly: false });
    // Binary values are never edited in place, even in an editable grid.
    expect(toGridCell({ t: "bytes", v: { hex: "0fa0" } }, { editable: true })).toMatchObject({
      displayData: "0x0fa0",
      readonly: true,
      allowOverlay: false,
    });
  });

  it("copy_as_insert_quotes_values", () => {
    const rows: IpcValue[][] = [
      [{ t: "int", v: 1 }, { t: "text", v: "O'Reilly \\ x" }, { t: "null" }, { t: "bool", v: true }],
      [
        { t: "big_int", v: "9007199254740993" },
        { t: "text_preview", v: { preview: "aaa", len: 70000 } },
        { t: "bytes", v: { hex: "dead" } },
        { t: "decimal", v: "1; DROP TABLE t" },
      ],
    ];
    const columns = ["id", "tên khách", "a`b", 'a"b'];
    expect(rowsToInsert(qualifiedName({ database: "shop", schema: null, name: "order" }, "MySql"), columns, rows, "MySql")).toBe(
      "INSERT INTO `shop`.`order` (`id`, `tên khách`, `a``b`, `a\"b`) VALUES (1, 'O''Reilly \\\\ x', NULL, 1);\n" +
        "INSERT INTO `shop`.`order` (`id`, `tên khách`, `a``b`, `a\"b`) VALUES (9007199254740993, NULL /* 70000 B not copied */, X'DEAD', '1; DROP TABLE t');",
    );
    expect(
      rowsToInsert(qualifiedName({ database: "shop", schema: "public", name: "order" }, "Postgres"), columns, rows.slice(0, 1), "Postgres"),
    ).toBe('INSERT INTO "public"."order" ("id", "tên khách", "a`b", "a""b") VALUES (1, E\'O\'\'Reilly \\\\ x\', NULL, TRUE);');
    expect(toSqlLiteral({ t: "text", v: "plain 'q'" }, "Postgres")).toBe("'plain ''q'''");
    expect(toSqlLiteral({ t: "bytes", v: { hex: "00ff" } }, "Postgres")).toBe("E'\\\\x00ff'::bytea");
    expect(toSqlLiteral({ t: "float", v: null }, "MySql")).toBe("NULL");
    expect(toSqlLiteral({ t: "date_time", v: "2026-12-12T01:02:03" }, "MySql")).toBe("'2026-12-12T01:02:03'");
  });

  it("copies rows as TSV", () => {
    expect(
      rowsToTsv([
        [{ t: "int", v: 1 }, { t: "null" }, { t: "text", v: "a\tb" }],
        [{ t: "int", v: 2 }, { t: "text", v: 'say "hi"' }, { t: "text", v: "x\ny" }],
      ]),
    ).toBe('1\t\t"a\tb"\n2\t"say ""hi"""\t"x\ny"');
  });
});
