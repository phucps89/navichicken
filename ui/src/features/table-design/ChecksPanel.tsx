import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { addCheck, elementMarks, isReadOnly, removeCheck, removedElements, updateCheck } from "./designModel";
import { ElementCard, type PanelProps, RemovedList } from "./panelParts";

export function ChecksPanel({ design, locked, issues, onEdit, onRestore, id }: PanelProps) {
  const { t } = useTranslation();
  const { draft, original } = design;
  const marks = elementMarks(original, draft);
  const unsupported = !design.capabilities.checks;

  return (
    <div className="flex flex-col gap-2">
      {unsupported ? (
        <p id={`${id}-checks-unsupported`} className="text-xs text-muted-foreground">
          {t("table_design.checks_unsupported")}
        </p>
      ) : null}
      {draft.checks.map((check, i) => {
        const label = check.name || `#${i + 1}`;
        const field = (name: string) => t("table_design.field_label", { column: label, field: name });
        return (
          <ElementCard
            key={check.id}
            id={id}
            element={check.id}
            label={label}
            mark={marks.get(check.id)}
            issues={issues}
            reason={isReadOnly(check) ? t("table_design.read_only_unsupported", { attributes: check.unsupported.join(", ") }) : null}
            frozen={unsupported}
            locked={locked}
            removeLabel={t("table_design.check.remove", { name: label })}
            onRemove={() => onEdit((d) => removeCheck(d, check.id))}
          >
            <Input
              className="h-7 w-48"
              value={check.name}
              placeholder={t("table_design.col.name")}
              aria-label={field(t("table_design.col.name"))}
              aria-invalid={issues.has(`${check.id}:name`)}
              onChange={(e) => onEdit((d) => updateCheck(d, check.id, { name: e.target.value }))}
            />
            {/* A textarea: an expression printed over several lines keeps them. */}
            <Textarea
              rows={1}
              className="min-h-7 min-w-64 flex-1 font-mono"
              value={check.expression}
              placeholder={t("table_design.expression")}
              aria-label={field(t("table_design.expression"))}
              aria-invalid={issues.has(`${check.id}:expression`)}
              onChange={(e) => onEdit((d) => updateCheck(d, check.id, { expression: e.target.value }))}
            />
          </ElementCard>
        );
      })}
      <div>
        <Button
          type="button"
          size="xs"
          variant="outline"
          disabled={locked || unsupported}
          aria-describedby={unsupported ? `${id}-checks-unsupported` : undefined}
          onClick={() => onEdit((d) => addCheck(d).draft)}
        >
          {t("table_design.check.add")}
        </Button>
      </div>
      <RemovedList
        label={t("table_design.check.removed")}
        removed={removedElements(original, draft).filter((r) => r.kind === "check")}
        locked={locked}
        onRestore={onRestore}
      />
    </div>
  );
}
