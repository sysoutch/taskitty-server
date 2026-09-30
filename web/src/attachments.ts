/** Browser-side helpers for the presigned attachment flow.
 *
 * Bytes never pass through the API: a file is hashed locally, streamed
 * straight to object storage over a short-lived presigned PUT, and only then
 * confirmed so the server can re-download and re-hash it before the digest may
 * enter the workspace manifest.
 */

export async function sha256Hex(data: ArrayBuffer): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", data);
  return Array.from(new Uint8Array(digest)).map(byte => byte.toString(16).padStart(2, "0")).join("");
}

/** Streams a file to a presigned PUT and reports upload progress.
 *
 * XMLHttpRequest is used because fetch cannot report request-body progress. No
 * authorization header goes out: the signature in the URL is the whole
 * credential, and the content type must match exactly what was signed.
 */
export function uploadToPresignedUrl(url: string, file: File, contentType: string, onProgress: (fraction: number) => void): Promise<void> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", url);
    xhr.setRequestHeader("Content-Type", contentType);
    xhr.upload.onprogress = event => { if (event.lengthComputable) onProgress(event.loaded / event.total); };
    xhr.onload = () => { if (xhr.status >= 200 && xhr.status < 300) resolve(); else reject(new Error(`Upload to object storage failed (${xhr.status})`)); };
    xhr.onerror = () => reject(new Error("Upload to object storage failed"));
    xhr.send(file);
  });
}

export function contentTypeFor(file: File): string {
  return file.type || "application/octet-stream";
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB"];
  let value = bytes; let unit = -1;
  do { value /= 1024; unit += 1; } while (value >= 1024 && unit < units.length - 1);
  return `${value.toFixed(1)} ${units[unit]}`;
}
