import { useSuspenseQuery } from "@tanstack/react-query";
import { createFileRoute, Link } from "@tanstack/react-router";
import { useState, type FormEvent } from "react";
import * as z from "zod/mini";
import { explain, listOptions, useDelete, useSave } from "@/features/{{resource}}/queries";

export const Route = createFileRoute("/")({
  // A link with nonsense in it shows the newest page. (`zod/mini`: full zod is far heavier.)
  validateSearch: z.object({ cursor: z.catch(z.optional(z.int().check(z.positive())), undefined) }),
  loaderDeps: ({ search }) => ({ cursor: search.cursor }),
  loader: ({ context, deps }) => context.queryClient.query({ ...listOptions(deps.cursor), staleTime: "static" }),
  component: Items,
});

function Items() {
  const { cursor } = Route.useSearch();
  const { data } = useSuspenseQuery(listOptions(cursor));
  const [title, setTitle] = useState("");
  const save = useSave();
  const remove = useDelete();
  const failed = save.error ?? remove.error;

  function add(event: FormEvent) {
    event.preventDefault();
    if (title.trim()) save.mutate({ title, done: false }, { onSuccess: () => setTitle("") });
  }

  return (
    <>
      <form onSubmit={add} className="flex gap-2">
        <input
          className="flex-1 rounded border px-3 py-2"
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          placeholder="New item"
          aria-label="New item"
          maxLength={200}
        />
        <button className="rounded border px-4" disabled={save.isPending}>
          Add
        </button>
      </form>
      {failed && <p role="alert" className="mt-2 text-red-600">{explain(failed)}</p>}
      <ul className="mt-4 divide-y divide-current/15">
        {data["{{resource}}"].map((item) => (
          <li key={item.id} className="flex items-center gap-3 py-2">
            <input
              type="checkbox"
              checked={item.done}
              onChange={() => save.mutate({ ...item, done: !item.done })}
              aria-label={`Done: ${item.title}`}
            />
            <Link to="/{{resource}}/$id" params={{ id: item.id }} className={item.done ? "flex-1 line-through opacity-60" : "flex-1"}>
              {item.title}
            </Link>
            <button onClick={() => remove.mutate(item.id)} aria-label={`Delete ${item.title}`}>
              ×
            </button>
          </li>
        ))}
      </ul>
      <nav className="mt-4 flex justify-between underline">
        {cursor ? <Link to="/">Newest</Link> : <span />}
        {data.next && (
          <Link to="/" search={{ cursor: data.next }}>
            Older
          </Link>
        )}
      </nav>
    </>
  );
}
