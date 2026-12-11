import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useId, useState } from "react";
import { ChallengeText } from "@/components/challenge-text";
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
  const [offer, setOffer] = useState<{ sites: string[]; fromBrowser: boolean } | null>(null);

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    const readOffer = async () => {
      if (!active) return;
      const hosts = await invoke<string[] | null>("take_website_override_offer");
      if (active && hosts !== null) {
        const incoming = { sites: hosts, fromBrowser: true };
        setOffer((current) => current ?? incoming);
      }
    };
    const subscription = listen("website-override-offer", () => void readOffer().catch(() => {}));
    void subscription.then(readOffer).catch(() => {});
    return () => {
      active = false;
      void subscription.then((unlisten) => unlisten()).catch(() => {});
    };
  }, []);

  if (!isTauri()) return null;
  return (
    <>
      <Button variant="ghost" size="sm" onClick={() => setOffer({ sites: [], fromBrowser: false })}>
        {m.intentional_override_title()}
      </Button>
      {offer && <OverrideDialog {...offer} onClose={() => setOffer(null)} />}
    </>
  );
}

function OverrideDialog({
  sites,
  fromBrowser,
  onClose,
}: {
  sites: string[];
  fromBrowser: boolean;
  onClose: () => void;
}) {
  const [site, setSite] = useState("");
  const [url, setUrl] = useState("");
  const [question, setQuestion] = useState<Question | null>(null);
  const [ticket, setTicket] = useState("");
  const [value, setValue] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [granted, setGranted] = useState(false);
  const id = useId();

  async function submit(selectedSite = site) {
    if (busy || granted) return;
    setError("");
    const confirmedUrl = question ? url : toWebUrl(selectedSite);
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

  const typedWords = value.trim().toLowerCase().split(/\s+/u);
  let wordIndex = 0;
  // The prompt is public. The desktop backend alone can check the saved answer.
  const promptParts = question?.question.split(/(\s+)/u).map((text) => {
    if (!text.trim()) return { text };
    const typed = typedWords[wordIndex++];
    return { text, tone: text.toLowerCase() === typed ? ("success" as const) : undefined };
  });

  return (
    <Dialog open onClose={onClose} title={m.intentional_override_title()}>
      {granted ? (
        <div className="mt-4 space-y-3">
          <p role="status">{m.override_granted()}</p>
          <Button onClick={onClose}>{m.common_close()}</Button>
        </div>
      ) : (
        <form
          className="mt-4 space-y-3"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          {question && (
            <p className="break-all text-muted-foreground text-sm">
              {new URL(url).hostname} · {question.list_name}
            </p>
          )}
          {!question && fromBrowser && (
            <p className="text-muted-foreground text-sm">{m.override_browser_address_missing()}</p>
          )}
          {!question && sites.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {sites.map((host) => (
                <Button
                  key={host}
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={busy}
                  onClick={() => {
                    setSite(host);
                    void submit(host);
                  }}
                >
                  {host}
                </Button>
              ))}
            </div>
          )}
          {question && !ticket && promptParts && (
            <ChallengeText id={`${id}-prompt`} text={question.question} parts={promptParts} />
          )}
          <label className="block text-sm" htmlFor={id}>
            {ticket ? m.override_minutes() : question ? m.override_answer() : m.override_website()}
          </label>
          <Input
            key={ticket ? "duration" : question ? "answer" : "website"}
            ref={focusInput}
            id={id}
            type="text"
            data-autofocus
            aria-describedby={question && !ticket ? `${id}-prompt` : undefined}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            inputMode={ticket ? "numeric" : undefined}
            autoComplete="off"
            value={question ? value : site}
            onChange={(event) => (question ? setValue : setSite)(event.target.value)}
          />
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
