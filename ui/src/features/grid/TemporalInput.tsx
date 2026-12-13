import { CalendarClock } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Calendar } from "@/components/ui/calendar";
import { Input } from "@/components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { cn } from "@/lib/utils";
import {
  formatTemporal,
  hasDate,
  hasOffset,
  hasTime,
  localOffset,
  nowParts,
  parseTemporal,
  type TemporalKind,
  type TemporalParts,
} from "./temporal";
import { codeInputProps } from "@/lib/codeInput";

/**
 * A text field for a date / time value with a picker beside it. The text is
 * the value (it can be typed directly); the picker only writes text in the
 * column's format (see `formatTemporal`). Escape or clicking outside closes
 * the picker without changing anything; an empty field stays empty (NULL
 * is only ever set explicitly elsewhere).
 */
export function TemporalInput({
  kind,
  value,
  onChange,
  label,
  original,
  className,
}: {
  kind: TemporalKind;
  value: string;
  onChange: (text: string) => void;
  /** Accessible name of the text field. */
  label: string;
  /** The value as the server returned it: its offset is kept for with-time-zone types. */
  original?: string;
  className?: string;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <span className={cn("flex items-center gap-1", className)}>
      <Input {...codeInputProps} aria-label={label} className="h-7 min-w-0 flex-1 font-mono text-xs" value={value} onChange={(e) => onChange(e.target.value)} />
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button type="button" variant="outline" size="icon" className="size-7 shrink-0" aria-label={t("temporal.pick")} title={t("temporal.pick")}>
            <CalendarClock className="size-3.5" />
          </Button>
        </PopoverTrigger>
        <PopoverContent className="w-auto p-2" align="end" aria-label={t("temporal.pick")}>
          {open ? (
            <PickerPanel
              kind={kind}
              value={value}
              original={original}
              onPick={(text) => {
                onChange(text);
                setOpen(false);
              }}
            />
          ) : null}
        </PopoverContent>
      </Popover>
    </span>
  );
}

/** Two-digit part of the time (`HH`, `MM`, `SS`), clamped to `max`. */
function TimePart(props: { label: string; value: number; max: number; onChange: (n: number) => void }) {
  return (
    <Input
      {...codeInputProps}
      aria-label={props.label}
      inputMode="numeric"
      className="h-7 w-11 px-1 text-center font-mono text-xs"
      value={String(props.value).padStart(2, "0")}
      onChange={(e) => {
        const n = Number(e.target.value.replace(/\D/g, "").slice(-2));
        if (Number.isFinite(n)) props.onChange(Math.min(n, props.max));
      }}
    />
  );
}

function PickerPanel(props: { kind: TemporalKind; value: string; original?: string; onPick: (text: string) => void }) {
  const { t } = useTranslation();
  const { kind } = props;
  const id = useId();
  const originalParts = props.original ? parseTemporal(props.original, kind) : null;
  const fallbackOffset = originalParts?.offset ?? localOffset();
  const dateOnly = kind === "date" || kind === "year";
  const [draft, setDraft] = useState<TemporalParts>(
    () => parseTemporal(props.value, kind) ?? originalParts ?? nowParts(null, dateOnly),
  );
  const set = (patch: Partial<TemporalParts>) => setDraft((d) => ({ ...d, ...patch }));
  const pick = (parts: TemporalParts) => props.onPick(formatTemporal(parts, kind, fallbackOffset));
  const now = () => {
    const parts = { ...nowParts(draft, dateOnly), offset: draft.offset };
    // Date-only values are complete at once; others can still be adjusted.
    if (dateOnly) pick(parts);
    else setDraft(parts);
  };
  const selected = new Date(draft.year, draft.month - 1, draft.day);

  return (
    <div className="grid gap-2 text-xs">
      {hasDate(kind) ? (
        <Calendar
          mode="single"
          required
          selected={selected}
          defaultMonth={selected}
          onSelect={(day: Date) => {
            const parts = { ...draft, year: day.getFullYear(), month: day.getMonth() + 1, day: day.getDate() };
            if (kind === "date") pick(parts);
            else setDraft(parts);
          }}
        />
      ) : null}
      {kind === "year" ? (
        <label className="flex items-center gap-2">
          {t("temporal.year")}
          <Input
            {...codeInputProps}
            inputMode="numeric"
            className="h-7 w-20 font-mono text-xs"
            value={String(draft.year)}
            onChange={(e) => set({ year: Number(e.target.value.replace(/\D/g, "").slice(0, 4)) || 0 })}
          />
        </label>
      ) : null}
      {hasTime(kind) ? (
        <div role="group" aria-labelledby={`${id}-time`} className="flex items-center gap-1">
          <span id={`${id}-time`} className="mr-1 text-muted-foreground">
            {t("temporal.time")}
          </span>
          <TimePart label={t("temporal.hour")} value={draft.hour} max={23} onChange={(hour) => set({ hour })} />:
          <TimePart label={t("temporal.minute")} value={draft.minute} max={59} onChange={(minute) => set({ minute })} />:
          <TimePart label={t("temporal.second")} value={draft.second} max={59} onChange={(second) => set({ second })} />
          {draft.fraction ? (
            <>
              .
              <Input
                {...codeInputProps}
                aria-label={t("temporal.fraction")}
                inputMode="numeric"
                className="h-7 w-20 px-1 font-mono text-xs"
                value={draft.fraction}
                onChange={(e) => set({ fraction: e.target.value.replace(/\D/g, "").slice(0, 6) })}
              />
            </>
          ) : null}
        </div>
      ) : null}
      {hasOffset(kind) ? (
        <label className="flex items-center gap-2">
          {t("temporal.offset")}
          <Input
            {...codeInputProps}
            className="h-7 w-20 font-mono text-xs"
            value={draft.offset ?? fallbackOffset}
            onChange={(e) => set({ offset: e.target.value })}
          />
        </label>
      ) : null}
      <div className="flex items-center gap-1">
        <Button type="button" variant="ghost" size="sm" className="h-7 px-2 text-xs" onClick={now}>
          {dateOnly ? t("temporal.today") : t("temporal.now")}
        </Button>
        {kind !== "date" ? (
          <Button type="button" size="sm" className="ml-auto h-7 px-2 text-xs" onClick={() => pick(draft)}>
            {t("temporal.use")}
          </Button>
        ) : null}
      </div>
    </div>
  );
}
