import type { UploadedIdeaImage } from "./capture-client";
import type { ClipboardEvent } from "react";

export const IDEA_IMAGE_TYPES = ["image/png", "image/jpeg", "image/webp"] as const;
export const IDEA_IMAGE_MAX_BYTES = 15 * 1024 * 1024;

export type LocalIdeaImage = {
  file: File;
  previewUrl: string;
  width: number;
  height: number;
};

export function clipboardImage(event: ClipboardEvent): File | null {
  for (const item of Array.from(event.clipboardData.items)) {
    if (item.kind === "file" && item.type.startsWith("image/")) return item.getAsFile();
  }
  return null;
}

/** All image files in a paste or drop (Finder copies and drags arrive as files). */
export function imageFiles(list: DataTransfer | null): File[] {
  if (!list) return [];
  const files = Array.from(list.files ?? []);
  const fromItems = files.length
    ? []
    : Array.from(list.items ?? [])
        .filter((item) => item.kind === "file")
        .map((item) => item.getAsFile())
        .filter((file): file is File => file !== null);
  return [...files, ...fromItems].filter(looksLikeImage);
}

/** Longest edge used when an image has to be re-encoded as JPEG. */
const CONVERTED_MAX_EDGE = 4096;

/**
 * PNG / JPEG / WebP within 15 MB are kept byte-for-byte. Anything else the WebView can decode
 * (HEIC photos, GIF, TIFF…) or anything over 15 MB is re-encoded as JPEG, longest edge ≤ 4096px.
 */
export async function prepareLocalIdeaImage(file: File): Promise<LocalIdeaImage> {
  const supported = IDEA_IMAGE_TYPES.includes(file.type as (typeof IDEA_IMAGE_TYPES)[number]);
  if (supported && file.size > 0 && file.size <= IDEA_IMAGE_MAX_BYTES) return prepareAsIs(file);
  if (!looksLikeImage(file)) throw new Error("只能添加图片文件");
  return prepareAsIs(await convertToJpeg(file));
}

export const prepareLocalImage = prepareLocalIdeaImage;

function looksLikeImage(file: File): boolean {
  return file.type.startsWith("image/") || /\.(heic|heif|png|jpe?g|webp|gif|tiff?|bmp)$/i.test(file.name);
}

async function convertToJpeg(file: File): Promise<File> {
  if (typeof createImageBitmap !== "function" || typeof document === "undefined") {
    throw new Error("这张图片的格式无法转换，请先导出为 JPEG 或 PNG");
  }
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(file);
  } catch {
    throw new Error("无法读取这张图片，请先导出为 JPEG 或 PNG");
  }
  const scale = Math.min(1, CONVERTED_MAX_EDGE / Math.max(bitmap.width, bitmap.height));
  const width = Math.max(1, Math.round(bitmap.width * scale));
  const height = Math.max(1, Math.round(bitmap.height * scale));
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (!context) {
    bitmap.close();
    throw new Error("无法转换这张图片");
  }
  context.drawImage(bitmap, 0, 0, width, height);
  bitmap.close();
  for (const quality of [0.9, 0.8, 0.7, 0.6]) {
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/jpeg", quality));
    if (blob && blob.size > 0 && blob.size <= IDEA_IMAGE_MAX_BYTES) {
      return new File([blob], `${file.name.replace(/\.[^.]+$/, "") || "image"}.jpg`, { type: "image/jpeg" });
    }
  }
  throw new Error("图片太大，压缩后仍超过 15 MB");
}

async function prepareAsIs(file: File): Promise<LocalIdeaImage> {
  if (!IDEA_IMAGE_TYPES.includes(file.type as (typeof IDEA_IMAGE_TYPES)[number])) {
    throw new Error("只支持 PNG、JPEG 或 WebP 图片");
  }
  if (file.size <= 0 || file.size > IDEA_IMAGE_MAX_BYTES) {
    throw new Error("图片必须小于 15 MB");
  }
  const previewUrl = `data:${file.type};base64,${arrayBufferToBase64(await file.arrayBuffer())}`;
  const dimensions = await imageDimensions(file, previewUrl);
  if (dimensions.width <= 0 || dimensions.height <= 0 || dimensions.width > 32768 || dimensions.height > 32768) {
    throw new Error("图片尺寸无效或过大");
  }
  return { file, previewUrl, ...dimensions };
}

export async function uploadLocalIdeaImage(
  image: LocalIdeaImage,
  upload: (
    mimeType: UploadedIdeaImage["mimeType"],
    dataBase64: string,
    width: number,
    height: number,
  ) => Promise<UploadedIdeaImage>,
): Promise<UploadedIdeaImage> {
  const dataBase64 = arrayBufferToBase64(await image.file.arrayBuffer());
  return upload(image.file.type as UploadedIdeaImage["mimeType"], dataBase64, image.width, image.height);
}

export function releaseLocalIdeaImage(image: LocalIdeaImage | null) {
  if (image?.previewUrl.startsWith("blob:")) URL.revokeObjectURL(image.previewUrl);
}

function arrayBufferToBase64(buffer: ArrayBuffer): string {
  const bytes = new Uint8Array(buffer);
  let binary = "";
  const chunk = 0x8000;
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk));
  }
  return btoa(binary);
}

async function imageDimensions(file: File, previewUrl: string): Promise<{ width: number; height: number }> {
  if (typeof createImageBitmap === "function") {
    const bitmap = await createImageBitmap(file);
    const result = { width: bitmap.width, height: bitmap.height };
    bitmap.close();
    return result;
  }
  return new Promise((resolve, reject) => {
    const image = new Image();
    image.onload = () => {
      resolve({ width: image.naturalWidth, height: image.naturalHeight });
    };
    image.onerror = () => {
      reject(new Error("无法读取图片尺寸"));
    };
    image.src = previewUrl;
  });
}
