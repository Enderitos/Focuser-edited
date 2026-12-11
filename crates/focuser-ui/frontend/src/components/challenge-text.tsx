type Part = { text: string; tone?: "success" | "destructive" };

export function ChallengeText({ id, text, parts }: { id?: string; text: string; parts: Part[] }) {
  return (
    <p
      id={id}
      className="max-h-60 select-all overflow-y-auto whitespace-pre-wrap break-all rounded-md border border-border bg-surface px-3 py-2 font-mono text-base text-foreground tracking-wide"
    >
      <span className="sr-only select-none">{text}</span>
      <span aria-hidden="true">
        {parts.map(({ text: part, tone }, index) => (
          <span
            // biome-ignore lint/suspicious/noArrayIndexKey: Challenge positions are fixed and stateless.
            key={index}
            className={
              tone === "success"
                ? "text-success"
                : tone === "destructive"
                  ? "text-destructive"
                  : undefined
            }
          >
            {part}
          </span>
        ))}
      </span>
    </p>
  );
}
