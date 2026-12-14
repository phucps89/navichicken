import { json } from "@codemirror/lang-json";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { useQuery } from "@tanstack/react-query";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useGatedCall } from "@/features/safety/useGatedCall";
import { baseExtensions } from "@/features/sql-editor/editorSetup";
import { commands, type ConnectionView_Serialize, type DocTarget, type DocWrite_Deserialize, type JsonInput } from "@/ipc/bindings";
import { call, IpcErrorException, useErrorText } from "@/ipc/client";
import { ejsonToShell, parseEjson } from "./ejsonDisplay";

/**
 * How a write from the document browser ended: it ran, the user cancelled
 * it (or the gate blocked it), or it failed (shown where it was made).
 */
export type WriteResult = { kind: "done" } | { kind: "cancelled" } | { kind: "error"; error: unknown };

/** The error code of a command's error, if it is one. */
export function errorCode(err: unknown): string | null {
  return err instanceof IpcErrorException ? err.error.code : null;
}

/** `mongo_write` behind the safety gate (Prod confirms writes; deletes always confirm). */
export function useMongoWrite(connection: ConnectionView_Serialize, connId: string, target: DocTarget) {
  return useGatedCall((token, op: DocWrite_Deserialize) => call(commands.mongoWrite(connId, target, op, token)), connection);
}

/** `db.<name>`, or `db.getCollection("<name>")` when the name is not a plain identifier (as mongosh needs). */
export function collectionExpr(name: string): string {
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(name) ? `db.${name}` : `db.getCollection(${JSON.stringify(name)})`;
}

/** A canonical Extended JSON `_id` as shell-JSON (`ObjectId("…")`); the text itself if it cannot be read. */
function idShell(id: string): string {
  try {
    return ejsonToShell(parseEjson(id), false);
  } catch {
    return id;
  }
}

/**
 * The write as the mongosh-like text the user reviews before it is sent:
 * `db.<coll>.replaceOne({_id: …}, …)`, `updateOne({_id: …}, {$set: …})`,
 * `insertMany([…])`, `deleteMany({_id: {$in: […]}})`. Ids are shown with
 * their constructors; documents and values as they will be sent.
 */
export function previewWrite(target: DocTarget, op: DocWrite_Deserialize): string {
  const coll = collectionExpr(target.collection);
  switch (op.t) {
    case "insert": {
      const docs = op.v.documents.trim();
      return `${coll}.insertMany(${docs.startsWith("[") ? docs : `[${docs}]`})`;
    }
    case "replace_by_id":
      return `${coll}.replaceOne({_id: ${idShell(op.v.id)}}, ${op.v.document.trim()})`;
    case "set_fields": {
      const parts: string[] = [];
      if (op.v.set.length > 0) parts.push(`$set: {${op.v.set.map(([path, value]) => `${JSON.stringify(path)}: ${value.trim()}`).join(", ")}}`);
      if (op.v.unset.length > 0) parts.push(`$unset: {${op.v.unset.map((path) => `${JSON.stringify(path)}: ""`).join(", ")}}`);
      return `${coll}.updateOne({_id: ${idShell(op.v.id)}}, {${parts.join(", ")}})`;
    }
    case "delete_by_ids":
      return `${coll}.deleteMany({_id: {$in: [${op.v.ids.map(idShell).join(", ")}]}})`;
    case "create_index":
      return `${coll}.createIndex(${op.v.keys.trim()})`;
    case "drop_index":
      return `${coll}.dropIndex(${JSON.stringify(op.v.name)})`;
  }
}

/** The reviewed operation, before it is sent. */
export function WritePreview({ target, op }: { target: DocTarget; op: DocWrite_Deserialize }) {
  const { t } = useTranslation();
  return (
    <div className="grid gap-1">
      <p className="text-sm text-muted-foreground">{t("mongo.write.review_hint")}</p>
      <pre
        aria-label={t("mongo.write.preview")}
        className="max-h-80 overflow-auto rounded border bg-muted/40 p-2 font-mono text-xs break-all whitespace-pre-wrap"
      >
        {previewWrite(target, op)}
      </pre>
    </div>
  );
}

/** What the document dialog does: edit the document at buffer `index` (its `_id` is `id`), or insert. */
export type DocumentRequest = { kind: "edit"; index: number; id: string } | { kind: "insert" };

const INSERT_TEMPLATE = "{\n  \n}";

/**
 * Edits one stored document as text, or inserts documents (one, or an
 * array). The editor's text comes from `mongo_document_text`: the whole
 * stored document, never a grid row. A document whose text cannot be
 * written back unchanged (`mongo.json_invalid` there) gets no editor: the
 * dialog says so, and that its fields can still be edited in the grid.
 *
 * Review checks the text (`mongo_check_json`, errors at their line and
 * column) and shows the operation (`replaceOne` / `insertMany`); Save sends
 * it through `onWrite` (the safety gate confirms on Prod). An edit carries
 * the loaded text as `expected`, so a document changed by anyone since it
 * was loaded is not replaced (`edit.affected_rows_mismatch`, then a reload). The dialog
 * closes when it ran; a cancelled confirmation goes back to the review.
 */
export function DocumentDialog({
  request,
  connId,
  target,
  resultId,
  onWrite,
  onClose,
}: {
  request: DocumentRequest;
  connId: string;
  target: DocTarget;
  resultId: string;
  onWrite: (op: DocWrite_Deserialize) => Promise<WriteResult>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent className="sm:max-w-3xl" aria-describedby={undefined}>
        <DialogHeader>
          <DialogTitle>{request.kind === "edit" ? t("mongo.doc.edit_title") : t("mongo.doc.insert_title")}</DialogTitle>
        </DialogHeader>
        {request.kind === "edit" ? (
          <EditDocument request={request} connId={connId} target={target} resultId={resultId} onWrite={onWrite} onClose={onClose} />
        ) : (
          <DocumentForm initial={INSERT_TEMPLATE} what="documents" connId={connId} target={target} toOp={(documents) => ({ t: "insert", v: { documents } })} onWrite={onWrite} onClose={onClose} />
        )}
      </DialogContent>
    </Dialog>
  );
}

/** Loads the stored document's text, then edits it. */
function EditDocument({
  request,
  connId,
  target,
  resultId,
  onWrite,
  onClose,
}: {
  request: Extract<DocumentRequest, { kind: "edit" }>;
  connId: string;
  target: DocTarget;
  resultId: string;
  onWrite: (op: DocWrite_Deserialize) => Promise<WriteResult>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const text = useQuery({
    queryKey: ["mongo_document_text", resultId, request.index],
    queryFn: () => call(commands.mongoDocumentText(resultId, request.index)),
    gcTime: 0,
    staleTime: 0,
    retry: false,
  });
  if (text.isPending) return <p className="text-sm text-muted-foreground">{t("mongo.doc.loading")}</p>;
  if (text.isError) {
    return (
      <p role="alert" className="text-sm text-destructive">
        {errorCode(text.error) === "mongo.json_invalid" ? t("mongo.doc.not_editable_as_text") : errorText(text.error)}
      </p>
    );
  }
  return (
    <DocumentForm
      initial={text.data}
      what="document"
      connId={connId}
      target={target}
      // Replaced only while the stored document is still the text the edit started from.
      toOp={(document) => ({ t: "replace_by_id", v: { id: request.id, document, expected: text.data } })}
      onWrite={onWrite}
      onClose={onClose}
    />
  );
}

type Step = { kind: "edit" } | { kind: "review"; op: DocWrite_Deserialize } | { kind: "saving"; op: DocWrite_Deserialize };

/** The editor, then the review of the operation it makes. */
function DocumentForm({
  initial,
  what,
  connId,
  target,
  toOp,
  onWrite,
  onClose,
}: {
  initial: string;
  what: JsonInput;
  connId: string;
  target: DocTarget;
  toOp: (text: string) => DocWrite_Deserialize;
  onWrite: (op: DocWrite_Deserialize) => Promise<WriteResult>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [text, setText] = useState(initial);
  const [step, setStep] = useState<Step>({ kind: "edit" });
  const [problem, setProblem] = useState<unknown>(null);
  const [checking, setChecking] = useState(false);

  const review = async () => {
    setProblem(null);
    setChecking(true);
    try {
      await call(commands.mongoCheckJson(connId, text, what));
      setStep({ kind: "review", op: toOp(text) });
    } catch (e) {
      setProblem(e);
    } finally {
      setChecking(false);
    }
  };

  const save = async (op: DocWrite_Deserialize) => {
    setProblem(null);
    setStep({ kind: "saving", op });
    const result = await onWrite(op);
    if (result.kind === "done") {
      onClose();
      return;
    }
    if (result.kind === "error") setProblem(result.error);
    setStep({ kind: "review", op });
  };

  return (
    <div className="grid min-w-0 gap-3">
      {step.kind === "edit" ? (
        <DocumentEditor text={text} label={t("mongo.doc.editor")} onEdit={setText} />
      ) : (
        <WritePreview target={target} op={step.op} />
      )}
      {problem ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(problem)}
        </p>
      ) : null}
      <DialogFooter>
        {step.kind === "edit" ? (
          <>
            <Button type="button" variant="outline" onClick={onClose}>
              {t("common.cancel")}
            </Button>
            <Button type="button" disabled={checking} onClick={() => void review()}>
              {t("mongo.write.review")}
            </Button>
          </>
        ) : (
          <>
            <Button type="button" variant="outline" disabled={step.kind === "saving"} onClick={() => setStep({ kind: "edit" })}>
              {t("mongo.write.back")}
            </Button>
            <Button type="button" disabled={step.kind === "saving"} onClick={() => void save(step.op)}>
              {t("mongo.write.save")}
            </Button>
          </>
        )}
      </DialogFooter>
    </div>
  );
}

/** A multi-line shell-JSON editor; `onEdit` gets the whole text after each change. */
function DocumentEditor({ text, label, onEdit }: { text: string; label: string; onEdit: (text: string) => void }) {
  const host = useRef<HTMLDivElement>(null);
  const latest = useRef(onEdit);
  useLayoutEffect(() => {
    latest.current = onEdit;
  });
  // The text it opens with (the parent keeps every later edit).
  const [opening] = useState(text);

  useEffect(() => {
    if (!host.current) return;
    const view = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: opening,
        extensions: [
          ...baseExtensions(false),
          json(),
          EditorView.contentAttributes.of({ "aria-label": label }),
          EditorView.updateListener.of((u) => {
            if (u.docChanged) latest.current(u.state.doc.toString());
          }),
        ],
      }),
    });
    return () => view.destroy();
  }, [opening, label]);

  return <div ref={host} className="h-96 min-w-0 overflow-hidden rounded-md border" />;
}
