import { type ComponentProps, memo } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { CopyButton } from "@/components/ui/copy-button";
import { cn } from "@/lib/cn";
import { HighlightedCode } from "@/lib/shiki";

const components: Components = {
  p: (p) => <p className="my-0 [&:not(:last-child)]:mb-[0.7em]" {...strip(p)} />,
  h1: (p) => <h3 className="mt-[1.1em] mb-[0.4em] text-[1.2em] leading-[1.4] font-semibold first:mt-0" {...strip(p)} />,
  h2: (p) => <h3 className="mt-[1.1em] mb-[0.4em] text-[1.1em] leading-[1.4] font-semibold first:mt-0" {...strip(p)} />,
  h3: (p) => <h4 className="mt-[1em] mb-[0.3em] text-[1em] font-semibold first:mt-0" {...strip(p)} />,
  h4: (p) => <h4 className="mt-[1em] mb-[0.3em] text-[1em] font-semibold first:mt-0" {...strip(p)} />,
  ul: (p) => <ul className="my-[0.6em] list-disc space-y-1 pl-5" {...strip(p)} />,
  ol: (p) => <ol className="my-[0.6em] list-decimal space-y-1 pl-5" {...strip(p)} />,
  blockquote: (p) => <blockquote className="my-2 border-l-2 border-border pl-3 text-secondary" {...strip(p)} />,
  a: (p) => (
    <a className="text-accent underline-offset-2 hover:underline" target="_blank" rel="noreferrer" {...strip(p)} />
  ),
  hr: () => <hr className="my-3 border-border" />,
  table: (p) => (
    <div className="my-[0.8em] overflow-x-auto">
      <table className="w-full border-collapse text-[0.93em]" {...strip(p)} />
    </div>
  ),
  th: (p) => <th className="border-b border-border py-2 pr-4 text-left font-semibold last:pr-0" {...strip(p)} />,
  td: (p) => (
    <td className="border-b border-border py-2 pr-4 align-top last:pr-0 [tr:last-child>&]:border-b-0" {...strip(p)} />
  ),
  pre: ({ node, ...rest }) => {
    const first = node?.children[0];
    const raw = first && "children" in first ? first.children.map((c) => ("value" in c ? c.value : "")).join("") : "";
    return (
      <div className="group/copy relative my-[0.8em]">
        {/* With a finger the copy button always shows: room above the code for it, so it covers none. */}
        <pre
          className="rounded-xl bg-code px-4 py-3 font-mono text-[12px] leading-[1.6] break-words whitespace-pre-wrap pointer-coarse:pt-7"
          {...rest}
        />
        <CopyButton text={raw.replace(/\n$/, "")} className="absolute top-1.5 right-1.5 bg-code/90" />
      </div>
    );
  },
  code: ({ className, children, node: _node, ...rest }) => {
    const lang = /language-([\w+#-]+)/.exec(className ?? "")?.[1] ?? null;
    const block = lang != null || String(children).includes("\n");
    return block ? (
      <code className={className} {...rest}>
        <HighlightedCode code={String(children).replace(/\n$/, "")} lang={lang} />
      </code>
    ) : (
      <code className="rounded bg-code px-[5px] py-px font-mono text-[12px]" {...rest}>
        {children}
      </code>
    );
  },
};

function strip<T extends { node?: unknown }>({ node: _node, ...rest }: T) {
  return rest;
}

/** Parsed again only when the text changes: the Transcript renders its rows anew with every update. */
export const Markdown = memo(function Markdown({ text, className }: { text: string; className?: string }) {
  return (
    <div className={cn("min-w-0 break-words", className)}>
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={components}>
        {text}
      </ReactMarkdown>
    </div>
  );
});

export type MarkdownProps = ComponentProps<typeof Markdown>;
