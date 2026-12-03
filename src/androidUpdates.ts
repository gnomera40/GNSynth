const latestReleaseUrl = "https://api.github.com/repos/gnomera40/GNSynth/releases/latest";
const androidApkName = "GNSynth-android-arm64.apk";

function versionParts(version: string): number[] | undefined {
  if (!/^v?\d+\.\d+(?:\.\d+)?$/.test(version)) return;
  const [major, minor, patch = 0] = version.replace(/^v/, "").split(".").map(Number);
  return [major, minor, patch];
}

export async function checkAndroidUpdate(installedVersion: string): Promise<string | null> {
  const response = await fetch(latestReleaseUrl, {
    headers: { Accept: "application/vnd.github+json" },
    signal: AbortSignal.timeout(10_000),
  });
  if (response.status === 404) return null;
  if (!response.ok) throw new Error("GitHub release check failed.");

  const release: { tag_name?: string; assets?: { name?: string }[] } = await response.json();
  const installed = versionParts(installedVersion);
  const tag = release.tag_name;
  const latest = typeof tag === "string" ? versionParts(tag) : undefined;
  if (!installed || !latest || !tag) throw new Error("Unrecognized release version.");
  if (!Array.isArray(release.assets) || !release.assets.some(asset => asset?.name === androidApkName)) return null;

  const firstDifference = latest.findIndex((part, index) => part !== installed[index]);
  return firstDifference >= 0 && latest[firstDifference] > installed[firstDifference]
    ? tag.replace(/^v/, "")
    : null;
}
