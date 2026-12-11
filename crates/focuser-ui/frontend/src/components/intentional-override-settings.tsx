import { Settings2 } from "lucide-react";
import { type FormEvent, useEffect, useId, useState } from "react";
import type { BlockList } from "@/bindings";
import { ProtectDialog, protectionActive, UnlockDialog } from "@/components/focus-lock-forms";
import { Button } from "@/components/ui/button";
import { Dialog, ErrorDialog } from "@/components/ui/dialog";
import { InlineError } from "@/components/ui/feedback";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useSetIntentionalOverride } from "@/lib/commands";
import { m } from "@/paraglide/messages.js";

export function IntentionalOverrideSettings({
  list,
  locked,
}: {
  list: BlockList;
  locked: boolean;
}) {
  const current = list.intentional_override;
  const [editing, setEditing] = useState<"enable" | "edit">();
  const mutation = useSetIntentionalOverride();
  const scope = list.intentional_override_protection;
  const [lockDialog, setLockDialog] = useState<"protect" | "unlock">();
  const [, setClock] = useState(0);
  const protectedSettings = protectionActive(scope?.protection);
  const disabled = locked || protectedSettings || mutation.isPending;
  useEffect(() => {
    if (!protectedSettings || !scope) return;
    const remaining = new Date(scope.protection.expires_at).getTime() - Date.now();
    if (remaining > 2_147_483_647) return;
    const timer = setTimeout(() => setClock((value) => value + 1), Math.max(1, remaining));
    return () => clearTimeout(timer);
  }, [protectedSettings, scope]);
  const switchId = useId();

  return (
    <div className="flex min-h-12 items-center gap-3 border-border border-t px-4 py-2">
      <Switch
        id={switchId}
        size="sm"
        checked={current?.enabled ?? false}
        disabled={disabled}
        onCheckedChange={(enabled) =>
          enabled && !current
            ? setEditing("enable")
            : current &&
              mutation.mutate({
                listId: list.id,
                enabled,
                question: current.question,
                answer: null,
              })
        }
      />
      <label htmlFor={switchId} className="text-foreground text-sm">
        {m.intentional_override_title()}
      </label>
      {current && (
        <Button
          className="ml-auto size-8"
          variant="ghost"
          size="icon"
          aria-label={m.intentional_override_edit()}
          aria-haspopup="dialog"
          disabled={disabled}
          onClick={() => setEditing("edit")}
        >
          <Settings2 />
        </Button>
      )}
      <Switch
        id={`${switchId}-protection`}
        size="sm"
        checked={protectedSettings}
        disabled={protectedSettings ? !scope?.lock : locked}
        onCheckedChange={(enabled) => setLockDialog(enabled ? "protect" : "unlock")}
      />
      <label htmlFor={`${switchId}-protection`} className="text-muted-foreground text-sm">
        {m.intentional_override_protect_settings()}
      </label>
      <ProtectDialog
        list={list}
        open={lockDialog === "protect" && !locked && !protectedSettings}
        overrideOnly
        onClose={() => setLockDialog(undefined)}
      />
      <UnlockDialog
        list={list}
        open={lockDialog === "unlock" && protectedSettings}
        overrideOnly
        onClose={() => setLockDialog(undefined)}
      />
      <Dialog
        open={editing !== undefined && !locked && !protectedSettings}
        title={m.intentional_override_title()}
        onClose={() => setEditing(undefined)}
      >
        <OverrideSettingsForm
          list={list}
          enabled={editing === "enable" || !!current?.enabled}
          onClose={() => setEditing(undefined)}
        />
      </Dialog>
      <ErrorDialog error={mutation.error} onClose={() => mutation.reset()} />
    </div>
  );
}

function OverrideSettingsForm({
  list,
  enabled,
  onClose,
}: {
  list: BlockList;
  enabled: boolean;
  onClose: () => void;
}) {
  const current = list.intentional_override;
  const [question, setQuestion] = useState(current?.question ?? "");
  const [answer, setAnswer] = useState("");
  const mutation = useSetIntentionalOverride();
  const questionId = useId();
  const answerId = useId();

  function save(event: FormEvent) {
    event.preventDefault();
    mutation.mutate(
      { listId: list.id, enabled, question, answer: answer.trim() ? answer : null },
      { onSuccess: onClose },
    );
  }

  return (
    <form onSubmit={save} className="mt-4 space-y-4">
      <label htmlFor={questionId} className="block space-y-1.5 text-foreground text-sm">
        <span>{m.intentional_override_question()}</span>
        <Input
          id={questionId}
          value={question}
          onChange={(event) => setQuestion(event.target.value)}
          data-autofocus
        />
      </label>
      <label htmlFor={answerId} className="block space-y-1.5 text-foreground text-sm">
        <span>{m.intentional_override_answer()}</span>
        <Input
          id={answerId}
          type="password"
          autoComplete="new-password"
          value={answer}
          placeholder={current ? m.intentional_override_keep_answer() : undefined}
          onChange={(event) => setAnswer(event.target.value)}
        />
      </label>
      <InlineError error={mutation.error} />
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" size="sm" onClick={onClose}>
          {m.lists_cancel()}
        </Button>
        <Button
          type="submit"
          size="sm"
          disabled={mutation.isPending || !question.trim() || (!current && !answer.trim())}
        >
          {m.common_save()}
        </Button>
      </div>
    </form>
  );
}
