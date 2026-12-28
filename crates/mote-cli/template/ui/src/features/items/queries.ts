import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { api, ApiError } from "@/lib/api";

export type Item = { id: number; title: string; done: boolean; created_at: string };
export type Page = { items: Item[]; next: number | null };

export const itemKeys = {
  all: ["items"] as const,
  list: (cursor?: number) => [...itemKeys.all, "list", cursor ?? null] as const,
  detail: (id: number) => [...itemKeys.all, "detail", id] as const,
};

export const itemList = (cursor?: number) =>
  queryOptions({ queryKey: itemKeys.list(cursor), queryFn: () => api<Page>(cursor ? `/api/{{resource}}?cursor=${cursor}` : "/api/{{resource}}") });

export const itemDetail = (id: number) =>
  queryOptions({ queryKey: itemKeys.detail(id), queryFn: () => api<Item>(`/api/{{resource}}/${id}`) });

/** Creates an item without an id, changes one with. */
export function useSaveItem() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ id, title, done }: { id?: number; title: string; done: boolean }) =>
      id ? api<Item>(`/api/{{resource}}/${id}`, "PUT", { title, done }) : api<Item>("/api/{{resource}}", "POST", { title, done }),
    onSuccess: () => client.invalidateQueries({ queryKey: itemKeys.all }),
  });
}

export function useDeleteItem() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (id: number) => api(`/api/{{resource}}/${id}`, "DELETE"),
    onSuccess: () => client.invalidateQueries({ queryKey: itemKeys.all }),
  });
}

export function explain(error: Error) {
  return error instanceof ApiError && error.code === "title_taken" ? "That title is taken." : error.message;
}
