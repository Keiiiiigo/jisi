import { afterEach, describe, expect, it, vi } from "vitest";
import {
  cancelProtectedLeave,
  notifyLeaveProtectionChanged,
  registerLeaveProtection,
  requestProtectedLeave,
} from "../../src/features/editing/leave-protection";

describe("leave protection coordinator", () => {
  let unregister = () => {};
  afterEach(() => unregister());

  it("没有未保存内容时立即继续离开", () => {
    const leave = vi.fn();
    unregister = registerLeaveProtection({ id: "clean", shouldProtect: () => false, request: vi.fn() });
    expect(requestProtectedLeave(leave, "navigate")).toBe(false);
    expect(leave).toHaveBeenCalledTimes(1);
  });

  it("有未保存内容时只交给当前编辑器一次并等待显式续行", () => {
    const leave = vi.fn();
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "dirty", shouldProtect: () => true, request });
    expect(requestProtectedLeave(leave, "exit")).toBe(true);
    expect(leave).not.toHaveBeenCalled();
    expect(request).toHaveBeenCalledWith(expect.any(Function), "exit");
    request.mock.calls[0][0]();
    expect(leave).toHaveBeenCalledTimes(1);
  });

  it("多个挂载编辑器全部批准后只继续一次", () => {
    const leave = vi.fn();
    const first = vi.fn();
    const second = vi.fn();
    const unregisterFirst = registerLeaveProtection({ id: "task", shouldProtect: () => true, request: first });
    const unregisterSecond = registerLeaveProtection({ id: "capture", shouldProtect: () => true, request: second });
    unregister = () => {
      unregisterFirst();
      unregisterSecond();
    };
    expect(requestProtectedLeave(leave, "exit")).toBe(true);
    first.mock.calls[0][0]();
    expect(leave).not.toHaveBeenCalled();
    second.mock.calls[0][0]();
    second.mock.calls[0][0]();
    expect(leave).toHaveBeenCalledTimes(1);
  });

  it("取消会使旧 revision 的迟到批准失效", () => {
    const leave = vi.fn();
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "capture", shouldProtect: () => true, request });
    requestProtectedLeave(leave, "navigate");
    const late = request.mock.calls[0][0];
    cancelProtectedLeave("navigate");
    late();
    expect(leave).not.toHaveBeenCalled();
  });

  it("内容 revision 改变会使旧批准失效并请求最新 revision", () => {
    const token = {};
    let revision = 1;
    const requests: Array<() => void> = [];
    const leave = vi.fn();
    unregister = registerLeaveProtection({
      id: "editor",
      instanceToken: token,
      revision: () => revision,
      shouldProtect: () => true,
      request: (approve) => requests.push(approve),
    });
    requestProtectedLeave(leave, "exit");
    revision = 2;
    notifyLeaveProtectionChanged("editor", token);
    requests[0]();
    expect(leave).not.toHaveBeenCalled();
    expect(requests).toHaveLength(2);
    requests[1]();
    expect(leave).toHaveBeenCalledTimes(1);
  });

  it("等待期间回到安全 baseline 会结束屏障且旧 token 无效", () => {
    const token = {};
    let revision = 1;
    let dirty = true;
    const request = vi.fn();
    const leave = vi.fn();
    unregister = registerLeaveProtection({
      id: "editor",
      instanceToken: token,
      revision: () => revision,
      shouldProtect: () => dirty,
      request,
    });
    requestProtectedLeave(leave, "navigate");
    const oldApproval = request.mock.calls[0][0];
    dirty = false;
    revision = 2;
    notifyLeaveProtectionChanged("editor", token);
    expect(leave).toHaveBeenCalledTimes(1);
    oldApproval();
    expect(leave).toHaveBeenCalledTimes(1);
  });

  it("同 ID 新实例不受旧 cleanup、通知或批准劫持", () => {
    const oldToken = {};
    const newToken = {};
    const oldRequest = vi.fn();
    const newRequest = vi.fn();
    const leave = vi.fn();
    const unregisterOld = registerLeaveProtection({
      id: "editor",
      instanceToken: oldToken,
      revision: () => 1,
      shouldProtect: () => true,
      request: oldRequest,
    });
    requestProtectedLeave(leave, "exit");
    const unregisterNew = registerLeaveProtection({
      id: "editor",
      instanceToken: newToken,
      revision: () => 1,
      shouldProtect: () => true,
      request: newRequest,
    });
    unregister = unregisterNew;
    unregisterOld();
    notifyLeaveProtectionChanged("editor", oldToken);
    oldRequest.mock.calls[0][0]();
    expect(leave).not.toHaveBeenCalled();
    expect(newRequest).toHaveBeenCalledTimes(1);
    newRequest.mock.calls[0][0]();
    expect(leave).toHaveBeenCalledTimes(1);
  });
});
