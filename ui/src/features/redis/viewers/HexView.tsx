import { useVirtualizer } from "@tanstack/react-virtual";
import { useRef } from "react";
import { useTranslation } from "react-i18next";

/** Bytes per row. */
const WIDTH = 16;
const ROW_HEIGHT = 20;

const hex2 = (b: number) => b.toString(16).padStart(2, "0");

/**
 * A read-only hex dump: offset, 16 bytes per row and their ASCII
 * (printable ASCII as is, any other byte as `.`). Only the rows in view are
 * rendered, so a value of many megabytes stays cheap.
 */
export function HexView({ bytes }: { bytes: Uint8Array }) {
  const { t } = useTranslation();
  const scrollRef = useRef<HTMLDivElement>(null);
  const rows = Math.ceil(bytes.length / WIDTH);
  // The virtualizer is read on every render (nothing here is memoized by the compiler).
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: rows,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 16,
  });

  if (bytes.length === 0) return <p className="text-sm text-muted-foreground">{t("redis.value.empty")}</p>;

  const grid = "grid grid-cols-[6rem_minmax(0,32rem)_10rem] gap-x-4";
  return (
    <div role="table" aria-label={t("redis.value.hex.table")} aria-rowcount={rows + 1} className="flex min-h-0 flex-col font-mono text-xs">
      <div role="rowgroup" className="border-b text-muted-foreground">
        <div role="row" aria-rowindex={1} className={grid}>
          <span role="columnheader">{t("redis.value.hex.offset")}</span>
          <span role="columnheader">{t("redis.value.hex.bytes")}</span>
          <span role="columnheader">{t("redis.value.hex.ascii")}</span>
        </div>
      </div>
      <div ref={scrollRef} role="rowgroup" className="max-h-96 min-h-0 overflow-auto">
        <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
          {virtualizer.getVirtualItems().map((item) => {
            const offset = item.index * WIDTH;
            const row = bytes.subarray(offset, offset + WIDTH);
            return (
              <div
                key={item.index}
                role="row"
                aria-rowindex={item.index + 2}
                className={`${grid} absolute top-0 left-0 w-full whitespace-pre`}
                style={{ transform: `translateY(${item.start}px)`, height: item.size }}
              >
                <span role="cell" className="text-muted-foreground">
                  {offset.toString(16).padStart(8, "0")}
                </span>
                <span role="cell">{Array.from(row, hex2).join(" ")}</span>
                <span role="cell">{Array.from(row, (b) => (b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : ".")).join("")}</span>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
