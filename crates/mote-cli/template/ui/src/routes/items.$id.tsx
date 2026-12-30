import { useSuspenseQuery } from "@tanstack/react-query";
import { createFileRoute, notFound } from "@tanstack/react-router";
import { useState, type FormEvent } from "react";
import { explain, type Item, detailOptions, useSave } from "@/features/{{resource}}/queries";
import { ApiError } from "@/lib/api";

export const Route = createFileRoute("/{{resource}}/$id")({
  params: { parse: ({ id }) => ({ id: Number(id) }), stringify: ({ id }) => ({ id: String(id) }) },
  loader: async ({ context, params }) => {
    if (!Number.isSafeInteger(params.id)) throw notFound();
    try {
      await context.queryClient.query({ ...detailOptions(params.id), staleTime: "static" });
    } catch (error) {
      throw error instanceof ApiError && error.status === 404 ? notFound() : error;
    }
  },
  component: Edit,
});

function Edit() {
  const { id } = Route.useParams();
  const { data } = useSuspenseQuery(detailOptions(id));
  return <ItemForm key={data.id} item={data} />;
}

function ItemForm({ item }: { item: Item }) {
  const [title, setTitle] = useState(item.title);
  const [done, setDone] = useState(item.done);
  const navigate = Route.useNavigate();
  const save = useSave();

  function submit(event: FormEvent) {
    event.preventDefault();
    save.mutate({ id: item.id, title, done }, { onSuccess: () => void navigate({ to: "/" }) });
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <input
        className="rounded border px-3 py-2"
        value={title}
        onChange={(e) => setTitle(e.target.value)}
        aria-label="Title"
        required
        maxLength={200}
      />
      <label className="flex gap-2">
        <input type="checkbox" checked={done} onChange={(e) => setDone(e.target.checked)} />
        Done
      </label>
      {save.error && <p role="alert" className="text-red-600">{explain(save.error)}</p>}
      <button className="self-start rounded border px-4 py-2" disabled={save.isPending}>
        Save
      </button>
    </form>
  );
}
