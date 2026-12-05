import { useEffect, useState } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getName } from "@tauri-apps/api/app";

/**
 * 侧栏顶部显示的名字。默认是这个应用自己的名字（谁打包就是谁的名字），
 * 在「设置 › 通用」里可以改成任何名字；只存在本机，不进数据库。
 */
const STORAGE_KEY = "workbench.workspace-name.v1";
const CHANGE_EVENT = "workbench:workspace-name";
export const FALLBACK_WORKSPACE_NAME = "我的工作台";
export const MAX_WORKSPACE_NAME = 20;

function readCustomName(): string {
  try {
    return localStorage.getItem(STORAGE_KEY)?.trim() ?? "";
  } catch {
    return "";
  }
}

export function saveWorkspaceName(value: string) {
  const name = value.trim().slice(0, MAX_WORKSPACE_NAME);
  try {
    if (name) localStorage.setItem(STORAGE_KEY, name);
    else localStorage.removeItem(STORAGE_KEY);
  } catch {
    /* 存不下就只在这次打开里生效 */
  }
  window.dispatchEvent(new CustomEvent(CHANGE_EVENT, { detail: name }));
}

/** 返回 [显示的名字, 自定义名字（没改过时为空）, 默认名字]。 */
export function useWorkspaceName(): { name: string; custom: string; defaultName: string } {
  const [custom, setCustom] = useState(readCustomName);
  const [defaultName, setDefaultName] = useState(FALLBACK_WORKSPACE_NAME);
  useEffect(() => {
    let active = true;
    if (isTauri())
      void getName()
        .then((value) => {
          if (active && value.trim()) setDefaultName(value.trim());
        })
        .catch(() => undefined);
    const onChange = (event: Event) => setCustom(((event as CustomEvent<string>).detail ?? "").trim());
    window.addEventListener(CHANGE_EVENT, onChange);
    return () => {
      active = false;
      window.removeEventListener(CHANGE_EVENT, onChange);
    };
  }, []);
  return { name: custom || defaultName, custom, defaultName };
}
