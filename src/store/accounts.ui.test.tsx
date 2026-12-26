import { beforeEach, expect, it, vi } from "vitest";
import type { AccountMeta } from "./types";
const invoke = vi.hoisted(() => vi.fn());
vi.mock("../platform/tauri", () => ({ invokeCommand: invoke }));
import { useAccounts, type AccountListing } from "./accounts";
const account = (region: string) => ({ id: "one", region }) as AccountMeta;
const listing = (region: string, skipped = 0): AccountListing => ({ accounts: [account(region)], skipped });
function pending<T>() { let resolve!: (v: T) => void; let reject!: (e: Error) => void; const promise = new Promise<T>((a, b) => { resolve = a; reject = b; }); return { promise, resolve, reject }; }
beforeEach(() => { invoke.mockReset(); useAccounts.setState({ accounts: [account("KR")], loading: false, error: null, readIssue: null }); });
it("ignores an older list result after a newer refresh", async () => {
  const old = pending<AccountListing>(), latest = pending<AccountListing>();
  invoke.mockReturnValueOnce(old.promise).mockReturnValueOnce(latest.promise);
  const a = useAccounts.getState().loadAccounts(), b = useAccounts.getState().loadAccounts();
  latest.resolve(listing("EU")); await b;
  old.resolve(listing("KR", 2)); await a;
  expect(useAccounts.getState().accounts[0].region).toBe("EU");
  expect(useAccounts.getState().readIssue).toBeNull();
});
it("does not roll back a local metadata update while loading", async () => {
  const read = pending<AccountListing>(); invoke.mockReturnValueOnce(read.promise);
  const loading = useAccounts.getState().loadAccounts();
  useAccounts.getState().updateAccount(account("NA"));
  read.resolve(listing("KR")); await loading;
  expect(useAccounts.getState().accounts[0].region).toBe("NA");
  expect(useAccounts.getState().loading).toBe(false);
});
it("an obsolete failure cannot replace newer success", async () => {
  const old = pending<AccountListing>(), latest = pending<AccountListing>();
  invoke.mockReturnValueOnce(old.promise).mockReturnValueOnce(latest.promise);
  const a = useAccounts.getState().loadAccounts(), b = useAccounts.getState().loadAccounts();
  latest.resolve(listing("EU")); await b;
  old.reject(new Error("outdated")); await a;
  expect(useAccounts.getState().error).toBeNull();
  expect(useAccounts.getState().readIssue).toBeNull();
});
it("keeps readable rows on partial load and on a failed refresh until retry succeeds", async () => {
  invoke.mockResolvedValueOnce(listing("EU", 2)).mockRejectedValueOnce(new Error("unavailable"))
    .mockResolvedValueOnce({ accounts: [], skipped: 0 });
  const { loadAccounts } = useAccounts.getState();
  await loadAccounts();
  expect(useAccounts.getState()).toMatchObject({ accounts: [account("EU")], readIssue: { skipped: 2 } });
  await loadAccounts();
  expect(useAccounts.getState()).toMatchObject({ accounts: [account("EU")], readIssue: "unavailable" });
  await loadAccounts();
  expect(useAccounts.getState()).toMatchObject({ accounts: [], readIssue: null, error: null });
});
it("distinguishes first read failure from empty success, without mislabeling a creation error", async () => {
  useAccounts.setState({ accounts: [] });
  const read = pending<AccountListing>();
  invoke.mockReturnValueOnce(read.promise);
  const loading = useAccounts.getState().loadAccounts();
  expect(useAccounts.getState().loading).toBe(true);
  read.reject(new Error("denied"));
  await loading;
  expect(useAccounts.getState()).toMatchObject({ loading: false, readIssue: "unavailable" });
  invoke.mockResolvedValueOnce({ accounts: [], skipped: 0 }).mockRejectedValueOnce(new Error("duplicate"));
  await useAccounts.getState().loadAccounts();
  await expect(useAccounts.getState().createAccount("one")).rejects.toThrow("duplicate");
  expect(useAccounts.getState().readIssue).toBeNull();
});
