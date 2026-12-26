import assert from "node:assert/strict";
import { relative, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  assertRepository,
  isDirectExecution,
  normalizeSemver,
  readOptions,
  required,
} from "./_cli.mjs";
import { normalizeTauriUpdate } from "./normalize-tauri-update.mjs";

const REPOSITORY = "ApexGP/cursor-byok";
const VERSION = "1.2.3-beta.1";

function baseRelease(assets) {
  return {
    tag_name: `v${VERSION}`,
    assets,
  };
}

test("rewrites GitHub API asset URLs to encoded public download URLs", () => {
  const assetName = "Cursor BYOK_1.2.3-beta.1+build 1_aarch64.app.tar.gz";
  const manifest = {
    version: VERSION,
    notes: "Release notes",
    pub_date: "2026-12-26T00:00:00Z",
    platforms: {
      "darwin-aarch64": {
        signature: "sig-darwin-arm64",
        url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/101`,
      },
    },
  };
  const release = baseRelease([
    {
      id: 101,
      name: assetName,
      browser_download_url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/Cursor.BYOK_1.2.3-beta.1+build.1_aarch64.app.tar.gz`,
    },
  ]);

  const normalized = normalizeTauriUpdate(manifest, release, REPOSITORY, VERSION);
  assert.equal(
    normalized.platforms["darwin-aarch64"].url,
    `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(assetName)}`,
  );
  assert.equal(normalized.platforms["darwin-aarch64"].signature, "sig-darwin-arm64");
  assert.equal(normalized.notes, "Release notes");
});

test("normalizes browser_download_url to canonical public URL", () => {
  const assetName = "Cursor BYOK_1.2.3-beta.1_x64.AppImage.tar.gz";
  const browserUrl = `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/Cursor.BYOK_1.2.3-beta.1_x64.AppImage.tar.gz`;
  const manifest = {
    version: VERSION,
    platforms: {
      "linux-x86_64": {
        signature: "sig-linux",
        url: browserUrl,
      },
    },
  };
  const release = baseRelease([
    {
      id: 202,
      name: assetName,
      browser_download_url: browserUrl,
    },
  ]);

  const normalized = normalizeTauriUpdate(manifest, release, REPOSITORY, `v${VERSION}`);
  assert.equal(
    normalized.platforms["linux-x86_64"].url,
    `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(assetName)}`,
  );
});

test("is idempotent for already-normalized public download URLs", () => {
  const assetName = "cursor-byok_1.2.3-beta.1_x64.app.tar.gz";
  const canonicalUrl = `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(assetName)}`;
  const release = baseRelease([
    {
      id: 303,
      name: assetName,
      browser_download_url: canonicalUrl,
    },
  ]);
  const manifest = {
    version: VERSION,
    platforms: {
      "darwin-x86_64": {
        signature: "sig-darwin-x64",
        url: canonicalUrl,
      },
    },
  };

  const first = normalizeTauriUpdate(manifest, release, REPOSITORY, VERSION);
  const snapshot = structuredClone(first);
  const second = normalizeTauriUpdate(first, release, REPOSITORY, VERSION);
  assert.deepEqual(second, snapshot);
  assert.equal(second.platforms["darwin-x86_64"].url, canonicalUrl);
});

test("normalizes multi-platform manifests across mixed URL sources", () => {
  const darwinArmName = "Cursor BYOK_aarch64.app.tar.gz";
  const darwinX64Name = "Cursor BYOK_x64.app.tar.gz";
  const linuxName = "cursor-byok_amd64.AppImage.tar.gz";
  const windowsName = "cursor-byok_x64-setup.nsis.zip";

  const release = baseRelease([
    {
      id: 1,
      name: darwinArmName,
      browser_download_url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/Cursor.BYOK_aarch64.app.tar.gz`,
    },
    {
      id: 2,
      name: darwinX64Name,
      browser_download_url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/Cursor.BYOK_x64.app.tar.gz`,
    },
    {
      id: 3,
      name: linuxName,
      browser_download_url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${linuxName}`,
    },
    {
      id: 4,
      name: windowsName,
    },
  ]);

  const manifest = {
    version: VERSION,
    platforms: {
      "darwin-aarch64": {
        signature: "sig-1",
        url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/1`,
      },
      "darwin-x86_64": {
        signature: "sig-2",
        url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/Cursor.BYOK_x64.app.tar.gz`,
      },
      "linux-x86_64": {
        signature: "sig-3",
        url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${linuxName}`,
      },
      "windows-x86_64": {
        signature: "sig-4",
        url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/4`,
      },
    },
  };

  const normalized = normalizeTauriUpdate(manifest, release, REPOSITORY, VERSION);
  assert.deepEqual(normalized.platforms, {
    "darwin-aarch64": {
      signature: "sig-1",
      url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(darwinArmName)}`,
    },
    "darwin-x86_64": {
      signature: "sig-2",
      url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(darwinX64Name)}`,
    },
    "linux-x86_64": {
      signature: "sig-3",
      url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(linuxName)}`,
    },
    "windows-x86_64": {
      signature: "sig-4",
      url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/${encodeURIComponent(windowsName)}`,
    },
  });
});

test("ignores release assets missing id or name", () => {
  const release = baseRelease([
    null,
    {},
    { id: 10 },
    { name: "missing-id.tar.gz", browser_download_url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/missing-id.tar.gz` },
    { id: 0, name: "zero-id.tar.gz" },
    { id: 42, name: "valid.tar.gz" },
  ]);

  const validManifest = {
    version: VERSION,
    platforms: {
      "linux-x86_64": {
        signature: "sig-valid",
        url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/42`,
      },
    },
  };
  const normalized = normalizeTauriUpdate(validManifest, release, REPOSITORY, VERSION);
  assert.equal(
    normalized.platforms["linux-x86_64"].url,
    `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/valid.tar.gz`,
  );

  const orphanManifest = {
    version: VERSION,
    platforms: {
      "linux-x86_64": {
        signature: "sig-orphan",
        url: `https://github.com/${REPOSITORY}/releases/download/v${VERSION}/missing-id.tar.gz`,
      },
    },
  };
  assert.throws(
    () => normalizeTauriUpdate(orphanManifest, release, REPOSITORY, VERSION),
    /unknown release asset/,
  );
});

test("rejects version or release tag mismatches and invalid metadata", () => {
  const release = baseRelease([{ id: 1, name: "app.tar.gz" }]);
  const validPlatforms = {
    "linux-x86_64": {
      signature: "sig",
      url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/1`,
    },
  };

  assert.throws(
    () =>
      normalizeTauriUpdate(
        { version: "9.9.9", platforms: validPlatforms },
        release,
        REPOSITORY,
        VERSION,
      ),
    /updater manifest version 9\.9\.9; expected 1\.2\.3-beta\.1/,
  );
  assert.throws(
    () =>
      normalizeTauriUpdate(
        { platforms: validPlatforms },
        release,
        REPOSITORY,
        VERSION,
      ),
    /updater manifest version is missing/,
  );
  assert.throws(
    () =>
      normalizeTauriUpdate(
        { version: VERSION, platforms: validPlatforms },
        { tag_name: "v9.9.9", assets: release.assets },
        REPOSITORY,
        VERSION,
      ),
    /GitHub release tag v9\.9\.9; expected v1\.2\.3-beta\.1/,
  );
  assert.throws(
    () =>
      normalizeTauriUpdate(
        { version: VERSION, platforms: validPlatforms },
        { assets: release.assets },
        REPOSITORY,
        VERSION,
      ),
    /GitHub release tag is missing/,
  );
  assert.throws(
    () =>
      normalizeTauriUpdate(
        { version: VERSION, platforms: validPlatforms },
        release,
        "invalid-repo",
        VERSION,
      ),
    /GitHub repository/,
  );
  assert.throws(
    () =>
      normalizeTauriUpdate(
        { version: VERSION, platforms: validPlatforms },
        release,
        REPOSITORY,
        "not-a-semver",
      ),
    /semantic version/,
  );
});

test("rejects missing platforms, url, signature, or unknown release assets", () => {
  const release = baseRelease([{ id: 1, name: "app.tar.gz" }]);

  for (const platforms of [undefined, null, [], {}]) {
    assert.throws(
      () =>
        normalizeTauriUpdate(
          { version: VERSION, platforms },
          release,
          REPOSITORY,
          VERSION,
        ),
      /has no platforms/,
    );
  }

  assert.throws(
    () =>
      normalizeTauriUpdate(
        {
          version: VERSION,
          platforms: {
            "linux-x86_64": {
              signature: "sig",
            },
          },
        },
        release,
        REPOSITORY,
        VERSION,
      ),
    /missing its URL or signature/,
  );

  assert.throws(
    () =>
      normalizeTauriUpdate(
        {
          version: VERSION,
          platforms: {
            "linux-x86_64": {
              url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/1`,
            },
          },
        },
        release,
        REPOSITORY,
        VERSION,
      ),
    /missing its URL or signature/,
  );

  assert.throws(
    () =>
      normalizeTauriUpdate(
        {
          version: VERSION,
          platforms: {
            "linux-x86_64": null,
          },
        },
        release,
        REPOSITORY,
        VERSION,
      ),
    /missing its URL or signature/,
  );

  assert.throws(
    () =>
      normalizeTauriUpdate(
        {
          version: VERSION,
          platforms: {
            "linux-x86_64": {
              signature: "sig",
              url: `https://api.github.com/repos/${REPOSITORY}/releases/assets/999`,
            },
          },
        },
        release,
        REPOSITORY,
        VERSION,
      ),
    /unknown release asset/,
  );

  assert.throws(
    () =>
      normalizeTauriUpdate(
        {
          version: VERSION,
          platforms: {
            "linux-x86_64": {
              signature: "sig",
              url: "https://evil.example/app.tar.gz",
            },
          },
        },
        release,
        REPOSITORY,
        VERSION,
      ),
    /unknown release asset/,
  );
});

test("_cli.mjs readOptions and required handle valid and boundary inputs", () => {
  assert.deepEqual([...readOptions([])], []);
  const options = readOptions([
    "--version",
    " 1.2.3 ",
    "--repository",
    REPOSITORY,
    "--empty",
    "   ",
  ]);
  assert.equal(required(options, "version"), "1.2.3");
  assert.equal(required(options, "repository"), REPOSITORY);

  assert.throws(() => required(options, "empty"), /--empty is required/);
  assert.throws(() => required(options, "missing"), /--missing is required/);
  assert.throws(() => readOptions(["--version"]), /invalid argument/);
  assert.throws(() => readOptions(["version", "1.2.3"]), /invalid argument/);
  assert.throws(() => readOptions(["--", "1.2.3"]), /invalid argument/);
});

test("_cli.mjs normalizeSemver and assertRepository validate inputs", () => {
  assert.equal(normalizeSemver("1.2.3"), "1.2.3");
  assert.equal(normalizeSemver("v1.2.3"), "1.2.3");
  assert.equal(normalizeSemver("  v0.1.0-beta.2  "), "0.1.0-beta.2");

  for (const invalid of ["", "latest", "vv1.2.3", "1.2", null, undefined, 123]) {
    assert.throws(() => normalizeSemver(invalid), /semantic version/);
  }

  assert.equal(assertRepository("ApexGP/cursor-byok"), "ApexGP/cursor-byok");
  for (const invalid of [
    "",
    "ApexGP",
    "ApexGP/",
    "/cursor-byok",
    "a/b/c",
    "ApexGP/cursor byok",
    " ApexGP/cursor-byok",
    null,
    undefined,
  ]) {
    assert.throws(() => assertRepository(invalid), /GitHub repository/);
  }
});

test("_cli.mjs isDirectExecution resolves both absolute and relative argv[1]", () => {
  const selfPath = fileURLToPath(import.meta.url);
  const relativePath = relative(process.cwd(), selfPath);

  assert.equal(isDirectExecution(import.meta.url, selfPath), true);
  assert.equal(isDirectExecution(import.meta.url, relativePath), true);
  assert.equal(
    isDirectExecution(import.meta.url, pathToFileURL(resolve(selfPath)).href),
    false,
  );
  assert.equal(isDirectExecution(import.meta.url, "./other-script.mjs"), false);
  assert.equal(isDirectExecution(import.meta.url, ""), false);
  assert.equal(isDirectExecution(import.meta.url, undefined), false);
});
