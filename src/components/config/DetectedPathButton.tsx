import { Button } from "../ui/Button";

export function DetectedPathButton({ path, current, en, disabled, onSelect }: {
  path?: string | null; current?: string; en: boolean; disabled?: boolean; onSelect: (path: string) => void;
}) {
  const normalize = (value: string) => value.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  if (!path || normalize(path) === normalize(current ?? "")) return null;
  return <Button size="sm" disabled={disabled} title={path} onClick={() => onSelect(path)}>
    {en ? "Use detected path" : "使用识别路径"}
  </Button>;
}
