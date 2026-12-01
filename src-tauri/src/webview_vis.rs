//! Windows 专属:窗口藏起来 ≠ WebView2 渲染器停手。
//!
//! 病根(2026-12 用户实锤:3060 上藏托盘后「GPU 3D」可到 30%):Tauri 的 `Window::hide()`
//! 只走 tao 的 `set_visible(false)` → `ShowWindow(SW_HIDE)`,**从不碰 WebView2 的
//! `ICoreWebView2Controller::IsVisible`**(wry 只在创建时按 attributes 设一次、以及它自己的
//! `webview.set_visible()` 里设,而 `WebviewWindow::hide()` 走的是 window 那条)。控制器仍报
//! 「可见」→ 渲染器继续按显示刷新率满帧合成;透明窗又让 Chromium 的遮挡检测失效(透明窗永不
//! 算「被挡」)→ 藏托盘后 GPU 一直在画,窗口越大 / 刷新率越高越明显。
//!
//! 修 = 给 main / float 挂 WndProc subclass,在 `WM_SHOWWINDOW` 上同步控制器可见性:
//! 藏 = `SetIsVisible(false)`(WebView2 官方「不渲染、少占资源」的开关),显示 = `true`。
//! 挂在 `WM_SHOWWINDOW` 而不是各处 hide/show 调用点,是为了**兜住所有路径**(✕ 藏托盘、
//! 托盘唤出、开机自启静默藏窗、悬浮窗让位/重开、以后新加的窗口操作),不必逐个改调用点。
//!
//! ⚠️ 本文件在 Mac 上完全不编译(cfg gate)→ **只能 Windows 真机验**(§8.1);
//! 验法:藏托盘后任务管理器 GPU「3D」应回落到 ~0,再唤出窗口内容正常(无白屏/不冻)。

use tauri::{AppHandle, Manager};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::WM_SHOWWINDOW;

/// subclass id:同一窗口内唯一即可(winmax 在 main 上用 1,这里用另一个值,互不踩)。
const SUBCLASS_ID: usize = 0x4C57;

/// 窗口过程要的东西:拿到 AppHandle 才能按 label 找 WebView2 控制器。
struct HookCtx {
  app: AppHandle,
  label: String,
}

unsafe extern "system" fn subclass_proc(
  hwnd: HWND,
  msg: u32,
  wparam: WPARAM,
  lparam: LPARAM,
  _id: usize,
  ctx: usize,
) -> LRESULT {
  if msg == WM_SHOWWINDOW {
    // wParam: 0 = 正在隐藏,非 0 = 正在显示。窗口过程跑在 UI 线程,不能在这里同步等
    // WebView2(with_webview 是向事件循环投递一条消息),投递出去、窗口过程立刻返回,
    // 事件循环下一拍就把控制器可见性切过去。
    let ctx = &*(ctx as *const HookCtx);
    set_controller_visible(&ctx.app, &ctx.label, wparam.0 != 0);
  }
  DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// 切换某个窗口的 WebView2 控制器可见性。窗口/WebView 还没就绪(启动期、已销毁)就静默跳过
/// —— 这只是一层省资源优化,失败不该影响窗口本身的显隐。
fn set_controller_visible(app: &AppHandle, label: &str, visible: bool) {
  let Some(win) = app.get_webview_window(label) else {
    return;
  };
  // with_webview 的闭包要 Send + 'static(它被投递到事件循环线程),label 得拷进去。
  let label = label.to_string();
  let _ = win.with_webview(move |wv| {
    // controller() 只在 UI 线程用;失败记一笔 warn,别让省电优化变成崩溃点。
    // SetIsVisible 是 COM 调用(unsafe),webview2-com 的签名是 `SetIsVisible(bool)`。
    if let Err(e) = unsafe { wv.controller().SetIsVisible(visible) } {
      tracing::warn!(err = %e, label = %label, visible = visible, "WebView2 可见性切换失败");
    }
  });
}

/// 给一个窗口挂上可见性 hook。`hwnd_raw` 传 `hwnd.0 as isize`(跨 windows-crate 版本安全,
/// 内部用本 crate 的 HWND 重建,与 winmax 同款)。
pub fn hook(app: &AppHandle, label: &str, hwnd_raw: isize) {
  let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
  let ctx = Box::into_raw(Box::new(HookCtx {
    app: app.clone(),
    label: label.to_string(),
  })) as usize;
  unsafe {
    if !SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, ctx).as_bool() {
      // 挂不上 = 退化回原样(只是省不了 GPU);把 ctx 收回,别泄漏。
      drop(Box::from_raw(ctx as *mut HookCtx));
      tracing::warn!(label = %label, "WebView2 可见性 hook 挂载失败");
    }
  }
}
