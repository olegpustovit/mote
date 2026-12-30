import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { api, ApiError } from "@/lib/api";

export type Item = { id: number; title: string; done: boolean; created_at: string };
export type Page = { "{{resource}}": Item[]; next: number | null };

export const keys = {
  all: ["{{resource}}"] as const,
  list: (cursor?: number) => [...keys.all, "list", cursor ?? null] as const,
  detail: (id: number) => [...keys.all, "detail", id] as const,
};

export const listOptions = (cursor?: number) =>
  queryOptions({ queryKey: keys.list(cursor), queryFn: () => api<Page>(cursor ? `/api/{{resource}}?cursor=${cursor}` : "/api/{{resource}}") });

export const detailOptions = (id: number) =>
  queryOptions({ queryKey: keys.detail(id), queryFn: () => api<Item>(`/api/{{resource}}/${id}`) });

/** Creates an item without an id, changes one with. */
export function useSave() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ id, title, done }: { id?: number; title: string; done: boolean }) =>
      id ? api<Item>(`/api/{{resource}}/${id}`, "PUT", { title, done }) : api<Item>("/api/{{resource}}", "POST", { title, done }),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.all }),
  });
}

export function useDelete() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (id: number) => api(`/api/{{resource}}/${id}`, "DELETE"),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.all }),
  });
}

export function explain(error: Error) {
  return error instanceof ApiError && error.code === "title_taken" ? "That title is taken." : error.message;
}
