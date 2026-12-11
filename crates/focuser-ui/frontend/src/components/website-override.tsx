import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { type FormEvent, useEffect, useId, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { isTauri } from "@/lib/transport";
import { m } from "@/paraglide/messages.js";

type Question = {
  status: "question";
  list_id: string;
  list_name: string;
  question: string;
};

type Reply =
  | Question
  | { status: "verified"; ticket: string }
  | { status: "unavailable" | "incorrect_answer" | "invalid_duration" | "granted" };

function toWebUrl(input: string): string | null {
  const text = input.trim();
  if (!text) return null;
  try {
    const url = new URL(text.includes("://") ? text : `https://${text}`);
    return ["http:", "https:"].includes(url.protocol) && !url.username && !url.password
      ? url.href
      : null;
  } catch {
    return null;
  }
}

function focusInput(input: HTMLInputElement | null) {
  input?.focus();
}

export function WebsiteOverride() {
  const [suggestions, setSuggestions] = useState<string[] | null>(null);

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    const offer = async () => {
      const hosts = await invoke<string[] | null>("take_website_override_offer");
      if (active && hosts?.length) setSuggestions((current) => current ?? hosts);
    };
    const subscription = listen("website-override-offer", () => void offer().catch(() => {}));
    void subscription.then(offer).catch(() => {});
    return () => {
      active = false;
      void subscription.then((unlisten) => unlisten()).catch(() => {});
    };
  }, []);

  if (!isTauri()) return null;
  return (
    <>
      <Button variant="ghost" size="sm" onClick={() => setSuggestions([])}>
        {m.intentional_override_title()}
      </Button>
      {suggestions && (
        <OverrideDialog suggestions={suggestions} onClose={() => setSuggestions(null)} />
      )}
    </>
  );
}

function OverrideDialog({ suggestions, onClose }: { suggestions: string[]; onClose: () => void }) {
  const [site, setSite] = useState(suggestions.length === 1 ? suggestions[0] : "");
  const [url, setUrl] = useState("");
  const [question, setQuestion] = useState<Question | null>(null);
  const [ticket, setTicket] = useState("");
  const [value, setValue] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [granted, setGranted] = useState(false);
  const id = useId();

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || granted) return;
    setError("");
    const confirmedUrl = question ? url : toWebUrl(site);
    if (!confirmedUrl) {
      setError(m.override_invalid_site());
      return;
    }

    setBusy(true);
    try {
      const action = !question
        ? { action: "question" }
        : !ticket
          ? { action: "answer", list_id: question.list_id, answer: value }
          : { action: "grant", list_id: question.list_id, ticket, minutes: value };
      const reply = await invoke<Reply>("website_override", {
        request: { url: confirmedUrl, ...action },
      });
      switch (reply.status) {
        case "question":
          setUrl(confirmedUrl);
          setQuestion(reply);
          break;
        case "verified":
          setTicket(reply.ticket);
          setValue("");
          break;
        case "granted":
          setGranted(true);
          break;
        case "incorrect_answer":
          setError(m.override_incorrect());
          break;
        case "invalid_duration":
          setError(m.override_invalid_duration());
          break;
        case "unavailable":
          setQuestion(null);
          setTicket("");
          setValue("");
          setError(m.override_unavailable());
          break;
      }
    } catch {
      setError(m.override_unavailable());
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog open onClose={onClose} title={m.intentional_override_title()}>
      {granted ? (
        <div className="mt-4 space-y-3">
          <p role="status">{m.override_granted()}</p>
          <Button onClick={onClose}>{m.common_close()}</Button>
        </div>
      ) : (
        <form className="mt-4 space-y-3" onSubmit={(event) => void submit(event)}>
          {question && (
            <p className="break-all text-muted-foreground text-sm">
              {new URL(url).hostname} · {question.list_name}
            </p>
          )}
          <label className="block text-sm" htmlFor={id}>
            {ticket ? m.override_minutes() : question ? question.question : m.override_website()}
          </label>
          <Input
            key={ticket ? "duration" : question ? "answer" : "website"}
            ref={focusInput}
            id={id}
            list={!question && suggestions.length > 0 ? `${id}-recent` : undefined}
            type={question && !ticket ? "password" : "text"}
            inputMode={ticket ? "numeric" : undefined}
            autoComplete="off"
            value={question ? value : site}
            onChange={(event) => (question ? setValue : setSite)(event.target.value)}
          />
          {!question && suggestions.length > 0 && (
            <datalist id={`${id}-recent`}>
              {suggestions.map((host) => (
                <option key={host} value={host} />
              ))}
            </datalist>
          )}
          {error && (
            <p role="alert" className="text-danger text-sm">
              {error}
            </p>
          )}
          <Button type="submit" disabled={busy}>
            {ticket
              ? m.override_start()
              : question
                ? m.override_continue()
                : m.override_confirm_site()}
          </Button>
        </form>
      )}
    </Dialog>
  );
}
