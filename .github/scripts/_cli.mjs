import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const SEMVER_PATTERN = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const REPOSITORY_PATTERN = /^[^/\s]+\/[^/\s]+$/;

export function readOptions(args) {
  const options = new Map();
  for (let index = 0; index < args.length; index += 2) {
    const name = args[index];
    const value = args[index + 1];
    if (
      typeof name !== "string" ||
      !name.startsWith("--") ||
      name.length <= 2 ||
      value === undefined
    ) {
      throw new Error(`invalid argument near ${name ?? "end of command"}`);
    }
    options.set(name.slice(2), value);
  }
  return options;
}

export function required(options, name) {
  const value = options.get(name)?.trim();
  if (!value) throw new Error(`--${name} is required`);
  return value;
}

export function normalizeSemver(raw) {
  const trimmed = typeof raw === "string" ? raw.trim() : "";
  const normalized = trimmed.replace(/^v/, "");
  if (!SEMVER_PATTERN.test(normalized)) {
    throw new Error(`invalid semantic version: ${raw}`);
  }
  return normalized;
}

export function assertRepository(repository) {
  if (typeof repository !== "string" || !REPOSITORY_PATTERN.test(repository)) {
    throw new Error(`invalid GitHub repository: ${repository}`);
  }
  return repository;
}

export function isDirectExecution(metaUrl, argv1) {
  if (typeof argv1 !== "string" || !argv1) return false;
  return pathToFileURL(resolve(argv1)).href === metaUrl;
}
