import { i18n } from "#i18n";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { type OverrideReply, requestOverride } from "@/lib/api";
import { send } from "@/lib/messages";
import "@/assets/tailwind.css";

const params = new URLSearchParams(location.hash.slice(1));
const channelUrl = params.get("channel") || undefined;

function targetUrl(raw: string | null): URL | null {
  if (!raw || !/^https?:\/\//.test(raw)) return null;
  try {
    return new URL(raw);
  } catch {
    return null;
  }
}

function IntentionalOverride({ url }: { url: URL }) {
  const [question, setQuestion] = useState<Extract<OverrideReply, { status: "question" }>>();
  const [ticket, setTicket] = useState<string>();
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    void requestOverride(url.href, channelUrl, { action: "question" }).then((reply) => {
      if (reply?.status === "question") setQuestion(reply);
      else setError(i18n.t("intentionalOverride.unavailable"));
    });
  }, [url]);

  useEffect(() => {
    input.current?.focus();
  }, [question, ticket]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!question || busy) return;
    setBusy(true);
    setError("");
    const reply = await requestOverride(
      url.href,
      channelUrl,
      ticket
        ? { action: "grant", list_id: question.list_id, ticket, minutes: value }
        : { action: "answer", list_id: question.list_id, answer: value },
    );
    setBusy(false);
    switch (reply?.status) {
      case "verified":
        setTicket(reply.ticket);
        setValue("");
        break;
      case "granted":
        await send({ type: "refresh" });
        location.replace(url.href);
        break;
      case "incorrect_answer":
        setError(i18n.t("intentionalOverride.incorrect"));
        break;
      case "invalid_duration":
        setError(i18n.t("intentionalOverride.invalidMinutes"));
        break;
      default:
        setTicket(undefined);
        setValue("");
        setError(i18n.t("intentionalOverride.unavailable"));
    }
  }

  return (
    <main className="flex min-h-screen items-center justify-center bg-background p-6">
      <section className="w-full max-w-lg rounded-2xl border border-border-strong bg-surface p-6">
        <h1 className="font-semibold text-2xl text-foreground">
          {i18n.t("intentionalOverride.title")}
        </h1>
        <p className="mt-2 break-all text-muted-foreground text-sm">{url.hostname}</p>
        {question && (
          <form onSubmit={(event) => void submit(event)} className="mt-6 flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{question.list_name}</p>
            <label htmlFor="override-value" className="font-medium text-foreground text-sm">
              {ticket ? i18n.t("intentionalOverride.minutes") : question.question}
            </label>
            <input
              key={ticket ? "minutes" : "answer"}
              id="override-value"
              type={ticket ? "text" : "password"}
              inputMode={ticket ? "numeric" : undefined}
              autoComplete="off"
              value={value}
              onChange={(event) => setValue(event.target.value)}
              ref={input}
              required
              className="rounded-lg border border-border-strong bg-elevated px-3 py-2 text-foreground focus-visible:outline-2 focus-visible:outline-primary"
            />
            <button
              type="submit"
              disabled={busy}
              className="rounded-xl bg-primary px-4 py-2.5 font-medium text-primary-foreground text-sm hover:bg-primary-hover disabled:opacity-50"
            >
              {ticket ? i18n.t("intentionalOverride.start") : i18n.t("intentionalOverride.continue")}
            </button>
          </form>
        )}
        {error && <p role="alert" className="mt-3 text-sm text-warning">{error}</p>}
        <a href={url.href} className="mt-4 inline-block text-muted-foreground text-sm hover:underline">
          {i18n.t("intentionalOverride.back")}
        </a>
      </section>
    </main>
  );
}

const root = document.getElementById("root");
const url = targetUrl(params.get("url"));
if (root && url) {
  document.title = i18n.t("intentionalOverride.title");
  createRoot(root).render(<IntentionalOverride url={url} />);
}
