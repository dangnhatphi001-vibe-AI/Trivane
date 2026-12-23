// ShadowBrowser shared Chromium (CEF) helper.
//
// One browser process hosts every Chromium tab as an off-screen (OSR) browser.
// The Rust orchestrator drives it through newline-delimited JSON commands on
// stdin and receives JSON events / raw RGBA frames on stdout.
//
// Binary output framing (little-endian u32 total payload length):
//   payload[0] = 1: JSON event, payload[1..] = UTF-8 JSON
//   payload[0] = 2: frame, payload[1..5] = u32 header length,
//                   header = JSON {tab,width,height,format:"bgra",
//                   dirty:[[x,y,w,h],...]}, then the dirty rectangles'
//                   BGRA pixels concatenated row by row, in dirty order.
//                   The shell keeps a persistent BGRA buffer per tab and
//                   copies only the dirty rows into it; cairo ARGB32 on
//                   little-endian is exactly BGRA in memory, so no
//                   channel swap or full-frame copy happens anywhere on
//                   this path (the old BGRA->RGBA scalar swap cost
//                   ~11ms/frame at 1280x800 — at 60fps that alone would
//                   eat most of a core on the target i3).
//
// This program only writes protocol data to stdout; diagnostics go to stderr
// and to the CEF log file.
//
// Permission/download policy is fail-closed until the Rust UI grows a
// prompt + download manager for CEF tabs (see
// docs/CEF-PERMISSION-DOWNLOAD.md): every media-access request (camera/mic/
// screen capture) and every permission prompt (geolocation, notifications,
// clipboard, ...) is denied explicitly and reported as a
// `permission_denied` event, and every download is blocked and reported as
// a `download_blocked` event. Nothing is granted or written to disk just
// because no handler was registered -- the CEF defaults depend on the
// Alloy/Chrome style (Alloy ignores prompts, leaving page promises
// unresolved; Chrome style would show its own UI / download handling).

#include <atomic>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <iostream>
#include <map>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <unistd.h>
#include <vector>

#include "include/base/cef_bind.h"
#include "include/base/cef_callback.h"
#include "include/cef_app.h"
#include "include/cef_browser.h"
#include "include/cef_client.h"
#include "include/cef_command_line.h"
#include "include/cef_devtools_message_observer.h"
#include "include/cef_display_handler.h"
#include "include/cef_download_handler.h"
#include "include/cef_frame.h"
#include "include/cef_jsdialog_handler.h"
#include "include/cef_life_span_handler.h"
#include "include/cef_load_handler.h"
#include "include/cef_permission_handler.h"
#include "include/cef_process_message.h"
#include "include/cef_render_handler.h"
#include "include/cef_request_handler.h"
#include "include/cef_task.h"
#include "include/cef_values.h"
#include "include/wrapper/cef_helpers.h"
#include "include/wrapper/cef_closure_task.h"

#include "third_party/nlohmann/json.hpp"

using json = nlohmann::json;

class BrowserEngine;
// Tab lives in the anonymous namespace below; pass identity as void*.
void NotifyTabClosed(int tab_id, const void* tab_identity);
bool IsShuttingDown();

namespace {

std::mutex g_out_mutex;

void WriteRaw(const void* data, size_t size) {
  const char* p = static_cast<const char*>(data);
  while (size > 0) {
    size_t n = fwrite(p, 1, size, stdout);
    if (n == 0) break;
    p += n;
    size -= n;
  }
  fflush(stdout);
}

void PutU32(std::vector<char>& out, uint32_t v) {
  out.push_back(static_cast<char>(v & 0xff));
  out.push_back(static_cast<char>((v >> 8) & 0xff));
  out.push_back(static_cast<char>((v >> 16) & 0xff));
  out.push_back(static_cast<char>((v >> 24) & 0xff));
}

void SendEvent(const json& event) {
  std::string body = event.dump(-1, ' ', false, json::error_handler_t::replace);
  std::vector<char> frame;
  frame.reserve(body.size() + 5);
  PutU32(frame, static_cast<uint32_t>(body.size() + 1));
  frame.push_back(1);
  frame.insert(frame.end(), body.begin(), body.end());
  std::lock_guard<std::mutex> lock(g_out_mutex);
  WriteRaw(frame.data(), frame.size());
}

struct DirtyRect {
  int x, y, w, h;
};

// Send one OSR frame as BGRA dirty rectangles, written straight out of
// CEF's paint buffer: no swap, no intermediate frame copy. `buffer` is
// the full width*height BGRA image CEF handed to OnPaint; only the
// dirty rows cross the pipe.
void SendFrame(int tab_id, const void* buffer, int width, int height,
               const std::vector<DirtyRect>& dirty) {
  if (!buffer || width <= 0 || height <= 0 || dirty.empty()) return;
  json rects = json::array();
  size_t pixels = 0;
  for (const auto& r : dirty) {
    rects.push_back({r.x, r.y, r.w, r.h});
    pixels += static_cast<size_t>(r.w) * static_cast<size_t>(r.h) * 4;
  }
  json header = {{"event", "frame"},
                 {"tab", tab_id},
                 {"width", width},
                 {"height", height},
                 {"format", "bgra"},
                 {"dirty", rects}};
  std::string h = header.dump();
  const size_t payload = 1 + 4 + h.size() + pixels;
  std::vector<char> prefix;
  prefix.reserve(4 + 1 + 4 + h.size());
  PutU32(prefix, static_cast<uint32_t>(payload));
  prefix.push_back(2);
  PutU32(prefix, static_cast<uint32_t>(h.size()));
  prefix.insert(prefix.end(), h.begin(), h.end());
  const char* src = static_cast<const char*>(buffer);
  const size_t stride = static_cast<size_t>(width) * 4;
  std::lock_guard<std::mutex> lock(g_out_mutex);
  WriteRaw(prefix.data(), prefix.size());
  for (const auto& r : dirty) {
    const size_t row_bytes = static_cast<size_t>(r.w) * 4;
    for (int y = 0; y < r.h; ++y) {
      WriteRaw(src + static_cast<size_t>(r.y + y) * stride +
                   static_cast<size_t>(r.x) * 4,
               row_bytes);
    }
  }
}

std::string ToUtf8(const CefString& s) {
  return s.ToString();
}

// Stable wire names for permission bitmasks, so the Rust UI never has to
// know CEF enum values. Unknown bits (newer CEF) surface as "unknown" and
// the raw mask travels in the event's `requested` field.
json MediaPermissionNames(uint32_t requested) {
  json names = json::array();
  uint32_t known = 0;
  auto add = [&](uint32_t bit, const char* name) {
    if (requested & bit) {
      names.push_back(name);
      known |= bit;
    }
  };
  add(CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE, "microphone");
  add(CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE, "camera");
  add(CEF_MEDIA_PERMISSION_DESKTOP_AUDIO_CAPTURE, "desktop_audio");
  add(CEF_MEDIA_PERMISSION_DESKTOP_VIDEO_CAPTURE, "screen_capture");
  if (requested & ~known) names.push_back("unknown");
  return names;
}

json PermissionTypeNames(uint32_t requested) {
  json names = json::array();
  uint32_t known = 0;
  auto add = [&](uint32_t bit, const char* name) {
    if (requested & bit) {
      names.push_back(name);
      known |= bit;
    }
  };
  add(CEF_PERMISSION_TYPE_AR_SESSION, "ar_session");
  add(CEF_PERMISSION_TYPE_CAMERA_PAN_TILT_ZOOM, "camera_pan_tilt_zoom");
  add(CEF_PERMISSION_TYPE_CAMERA_STREAM, "camera");
  add(CEF_PERMISSION_TYPE_CAPTURED_SURFACE_CONTROL, "captured_surface_control");
  add(CEF_PERMISSION_TYPE_CLIPBOARD, "clipboard");
  add(CEF_PERMISSION_TYPE_TOP_LEVEL_STORAGE_ACCESS, "top_level_storage_access");
  add(CEF_PERMISSION_TYPE_DISK_QUOTA, "disk_quota");
  add(CEF_PERMISSION_TYPE_LOCAL_FONTS, "local_fonts");
  add(CEF_PERMISSION_TYPE_GEOLOCATION, "geolocation");
  add(CEF_PERMISSION_TYPE_HAND_TRACKING, "hand_tracking");
  add(CEF_PERMISSION_TYPE_IDENTITY_PROVIDER, "identity_provider");
  add(CEF_PERMISSION_TYPE_IDLE_DETECTION, "idle_detection");
  add(CEF_PERMISSION_TYPE_MIC_STREAM, "microphone");
  add(CEF_PERMISSION_TYPE_MIDI_SYSEX, "midi_sysex");
  add(CEF_PERMISSION_TYPE_MULTIPLE_DOWNLOADS, "multiple_downloads");
  add(CEF_PERMISSION_TYPE_NOTIFICATIONS, "notifications");
  add(CEF_PERMISSION_TYPE_KEYBOARD_LOCK, "keyboard_lock");
  add(CEF_PERMISSION_TYPE_POINTER_LOCK, "pointer_lock");
  add(CEF_PERMISSION_TYPE_PROTECTED_MEDIA_IDENTIFIER, "protected_media_identifier");
  add(CEF_PERMISSION_TYPE_REGISTER_PROTOCOL_HANDLER, "register_protocol_handler");
  add(CEF_PERMISSION_TYPE_STORAGE_ACCESS, "storage_access");
  add(CEF_PERMISSION_TYPE_VR_SESSION, "vr_session");
  add(CEF_PERMISSION_TYPE_WEB_APP_INSTALLATION, "web_app_installation");
  add(CEF_PERMISSION_TYPE_WINDOW_MANAGEMENT, "window_management");
  add(CEF_PERMISSION_TYPE_FILE_SYSTEM_ACCESS, "file_system_access");
  // CEF 158 renamed this enumerator (bit 25) to *_DEPRECATED; the wire
  // name stays "local_network_access" either way.
  add(CEF_PERMISSION_TYPE_LOCAL_NETWORK_ACCESS_DEPRECATED, "local_network_access");
  add(CEF_PERMISSION_TYPE_LOCAL_NETWORK, "local_network");
  add(CEF_PERMISSION_TYPE_LOOPBACK_NETWORK, "loopback_network");
  add(CEF_PERMISSION_TYPE_SENSORS, "sensors");
  add(CEF_PERMISSION_TYPE_AMBIENT_LOGIN, "ambient_login");
  if (requested & ~known) names.push_back("unknown");
  return names;
}

int KeyCodeForName(const std::string& key) {
  if (key == "Enter") return 13;
  if (key == "Backspace") return 8;
  if (key == "Tab") return 9;
  if (key == "Escape") return 27;
  if (key == "Space") return 32;
  if (key == "PageUp") return 33;
  if (key == "PageDown") return 34;
  if (key == "End") return 35;
  if (key == "Home") return 36;
  if (key == "ArrowLeft") return 37;
  if (key == "ArrowUp") return 38;
  if (key == "ArrowRight") return 39;
  if (key == "ArrowDown") return 40;
  if (key == "Delete") return 46;
  if (key.size() == 1) {
    char c = key[0];
    if (c >= 'a' && c <= 'z') return c - 'a' + 'A';
    if (c >= 'A' && c <= 'Z') return c;
    if (c >= '0' && c <= '9') return c;
  }
  return 0;
}

bool IsPrintableKey(const std::string& key) {
  return key == "Space" || key.size() == 1;
}

char16_t CharForSpecialKey(const std::string& key) {
  if (key == "Enter") return '\r';
  if (key == "Backspace") return '\b';
  if (key == "Tab") return '\t';
  if (key == "Escape") return 27;
  if (key == "Space") return ' ';
  if (key.size() == 1) return static_cast<unsigned char>(key[0]);
  return 0;
}

std::map<int, CefRefPtr<CefBrowser>> g_browser_by_id;

class Tab : public CefClient,
            public CefRenderHandler,
            public CefLifeSpanHandler,
            public CefLoadHandler,
            public CefDisplayHandler,
            public CefRequestHandler,
            public CefJSDialogHandler,
            public CefPermissionHandler,
            public CefDownloadHandler,
            public CefDevToolsMessageObserver {
 public:
  Tab(int tab_id, int width, int height, bool visible, int renderer_limit)
      : tab_id_(tab_id),
        width_(width),
        height_(height),
        visible_(visible),
        renderer_limit_(renderer_limit) {}

  int tab_id() const { return tab_id_; }
  CefRefPtr<CefBrowser> browser() {
    std::lock_guard<std::mutex> lock(browser_mutex_);
    return browser_;
  }
  void set_browser(CefRefPtr<CefBrowser> b) {
    std::lock_guard<std::mutex> lock(browser_mutex_);
    browser_ = b;
  }

  // CefClient
  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return this; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return this; }
  CefRefPtr<CefLoadHandler> GetLoadHandler() override { return this; }
  CefRefPtr<CefDisplayHandler> GetDisplayHandler() override { return this; }
  CefRefPtr<CefRequestHandler> GetRequestHandler() override { return this; }
  CefRefPtr<CefJSDialogHandler> GetJSDialogHandler() override { return this; }
  CefRefPtr<CefPermissionHandler> GetPermissionHandler() override { return this; }
  CefRefPtr<CefDownloadHandler> GetDownloadHandler() override { return this; }

  // CefRenderHandler
  void GetViewRect(CefRefPtr<CefBrowser> browser, CefRect& rect) override {
    rect = CefRect(0, 0, width_.load(), height_.load());
  }
  void OnPaint(CefRefPtr<CefBrowser> browser,
               PaintElementType type,
               const RectList& dirtyRects,
               const void* buffer,
               int width,
               int height) override {
    if (type != PET_VIEW || !visible_.load() || closing_.load()) return;
    if (!buffer || width <= 0 || height <= 0) return;
    // Clamp CEF's dirty rects to the view. Fall back to one full-frame
    // rect when the shell's persistent buffer cannot be trusted (first
    // paint, resize, tab just became visible after the shell dropped
    // background updates) or when dirty tracking stops paying (many
    // rects, or >=90% of the frame dirty — scrolling usually damages
    // the whole viewport anyway).
    std::vector<DirtyRect> dirty;
    int64_t dirty_area = 0;
    for (const auto& r : dirtyRects) {
      int x = std::max(0, r.x);
      int y = std::max(0, r.y);
      int w = std::min(width, r.x + r.width) - x;
      int h = std::min(height, r.y + r.height) - y;
      if (w <= 0 || h <= 0) continue;
      dirty.push_back({x, y, w, h});
      dirty_area += static_cast<int64_t>(w) * h;
    }
    const int64_t full_area = static_cast<int64_t>(width) * height;
    if (force_full_frame_.exchange(false) || dirty.empty() ||
        dirty.size() > 32 || dirty_area * 10 >= full_area * 9) {
      dirty = {{0, 0, width, height}};
    }
    // CEF hands us BGRA with an opaque white background_color, and the
    // shell paints it as cairo ARGB32 (BGRA in memory on
    // little-endian): send it as-is, no channel swap.
    SendFrame(tab_id_, buffer, width, height, dirty);
    frames_sent_.fetch_add(1);
  }
  bool GetScreenInfo(CefRefPtr<CefBrowser> browser, CefScreenInfo& info) override {
    info.device_scale_factor = 1.0f;
    return false;
  }

  // CefLifeSpanHandler
  void OnAfterCreated(CefRefPtr<CefBrowser> browser) override {
    set_browser(browser);
    g_browser_by_id[browser->GetIdentifier()] = browser;
    // CreateBrowser is asynchronous: the tab may have been closed (or the
    // helper asked to shut down) before this callback fires. Close the
    // just-created browser immediately instead of resurrecting a zombie tab
    // that keeps loading/painting after its `closed` event.
    if (closing_.load() || IsShuttingDown()) {
      // Defer the close out of this callback: calling CloseBrowser
      // synchronously inside OnAfterCreated crashes the OSR browser
      // (segfault right after OnBeforeClose). The posted task runs on
      // the UI thread once creation has fully unwound.
      CefPostTask(TID_UI, base::BindOnce(
                              [](CefRefPtr<CefBrowser> b) {
                                b->GetHost()->CloseBrowser(true);
                              },
                              browser));
      return;
    }
    devtools_registration_ = browser->GetHost()->AddDevToolsMessageObserver(this);
    if (!visible_.load()) browser->GetHost()->WasHidden(true);
    // Apply state the UI sent while creation was still pending (the GUI
    // sends focus right after create, before this callback can fire).
    if (has_focus_.load()) browser->GetHost()->SetFocus(focused_.load());
    std::string pending_url;
    {
      std::lock_guard<std::mutex> lock(pending_mutex_);
      pending_url = pending_url_;
      pending_url_.clear();
    }
    if (!pending_url.empty()) {
      browser->GetMainFrame()->LoadURL(CefString(pending_url));
    }
    SendEvent({{"event", "created"},
               {"tab", tab_id_},
               {"browser", browser->GetIdentifier()}});
  }
  bool OnBeforePopup(CefRefPtr<CefBrowser> browser,
                     CefRefPtr<CefFrame> frame,
                     int popup_id,
                     const CefString& target_url,
                     const CefString& target_frame_name,
                     CefLifeSpanHandler::WindowOpenDisposition target_disposition,
                     bool user_gesture,
                     const CefPopupFeatures& popupFeatures,
                     CefWindowInfo& windowInfo,
                     CefRefPtr<CefClient>& client,
                     CefBrowserSettings& settings,
                     CefRefPtr<CefDictionaryValue>& extra_info,
                     bool* no_javascript_access) override {
    const std::string url = ToUtf8(target_url);
    if (!url.empty()) {
      SendEvent(
          {{"event", "popup"}, {"tab", tab_id_}, {"url", url}, {"gesture", user_gesture}});
    }
    return true;
  }
  void OnBeforeClose(CefRefPtr<CefBrowser> browser) override {
    g_browser_by_id.erase(browser->GetIdentifier());
    SendEvent({{"event", "closed"}, {"tab", tab_id_}, {"browser", browser->GetIdentifier()}});
    set_browser(nullptr);
    closed_.store(true);
    NotifyTabClosed(tab_id_, this);
  }

  // CefLoadHandler
  void OnLoadingStateChange(CefRefPtr<CefBrowser> browser,
                            bool isLoading,
                            bool canGoBack,
                            bool canGoForward) override {
    SendEvent({{"event", "loading_state"},
               {"tab", tab_id_},
               {"loading", isLoading},
               {"can_back", canGoBack},
               {"can_forward", canGoForward}});
  }
  void OnLoadStart(CefRefPtr<CefBrowser> browser,
                   CefRefPtr<CefFrame> frame,
                   TransitionType transition_type) override {
    if (!frame->IsMain()) return;
    SendEvent({{"event", "load_start"}, {"tab", tab_id_}, {"url", ToUtf8(frame->GetURL())}});
  }
  void OnLoadEnd(CefRefPtr<CefBrowser> browser,
                 CefRefPtr<CefFrame> frame,
                 int httpStatusCode) override {
    if (!frame->IsMain()) return;
    SendEvent({{"event", "load_end"},
               {"tab", tab_id_},
               {"url", ToUtf8(frame->GetURL())},
               {"http_status", httpStatusCode}});
  }
  void OnLoadError(CefRefPtr<CefBrowser> browser,
                   CefRefPtr<CefFrame> frame,
                   ErrorCode errorCode,
                   const CefString& errorText,
                   const CefString& failedUrl) override {
    if (!frame->IsMain()) return;
    SendEvent({{"event", "load_error"},
               {"tab", tab_id_},
               {"code", static_cast<int>(errorCode)},
               {"error", ToUtf8(errorText)},
               {"url", ToUtf8(failedUrl)}});
  }

  // CefDisplayHandler
  void OnAddressChange(CefRefPtr<CefBrowser> browser,
                       CefRefPtr<CefFrame> frame,
                       const CefString& url) override {
    if (!frame->IsMain()) return;
    SendEvent({{"event", "url"}, {"tab", tab_id_}, {"url", ToUtf8(url)}});
  }
  void OnTitleChange(CefRefPtr<CefBrowser> browser, const CefString& title) override {
    SendEvent({{"event", "title"}, {"tab", tab_id_}, {"title", ToUtf8(title)}});
  }
  void OnFullscreenModeChange(CefRefPtr<CefBrowser> browser,
                              bool fullscreen) override {
    SendEvent({{"event", "fullscreen"},
               {"tab", tab_id_},
               {"fullscreen", fullscreen}});
  }
  bool OnConsoleMessage(CefRefPtr<CefBrowser> browser,
                        cef_log_severity_t level,
                        const CefString& message,
                        const CefString& source,
                        int line) override {
    if (level >= LOGSEVERITY_ERROR) {
      SendEvent({{"event", "console"},
                 {"tab", tab_id_},
                 {"level", static_cast<int>(level)},
                 {"message", ToUtf8(message)},
                 {"source", ToUtf8(source)},
                 {"line", line}});
    }
    return false;
  }

  // CefRequestHandler
  void OnRenderProcessTerminated(CefRefPtr<CefBrowser> browser,
                                 TerminationStatus status,
                                 int error_code,
                                 const CefString& error_string) override {
    SendEvent({{"event", "crashed"},
               {"tab", tab_id_},
               {"status", static_cast<int>(status)},
               {"code", error_code},
               {"error", ToUtf8(error_string)}});
  }

  // CefJSDialogHandler: native dialogs are unavailable in windowless mode, so
  // acknowledge them and let the UI decide whether to show a toast.
  bool OnJSDialog(CefRefPtr<CefBrowser> browser,
                  const CefString& origin_url,
                  JSDialogType dialog_type,
                  const CefString& message_text,
                  const CefString& default_prompt_text,
                  CefRefPtr<CefJSDialogCallback> callback,
                  bool& suppress_message) override {
    SendEvent({{"event", "jsdialog"},
               {"tab", tab_id_},
               {"message", ToUtf8(message_text)}});
    if (callback) callback->Continue(true, default_prompt_text);
    return true;
  }
  bool OnBeforeUnloadDialog(CefRefPtr<CefBrowser> browser,
                            const CefString& message_text,
                            bool is_reload,
                            CefRefPtr<CefJSDialogCallback> callback) override {
    if (callback) callback->Continue(true, CefString());
    return true;
  }

  // CefPermissionHandler: fail-closed. There is no permission prompt UI
  // in the Rust shell yet, so every request is denied explicitly --
  // returning false would fall back to style-dependent defaults (Alloy
  // ignores prompts and page promises never resolve; Chrome style would
  // show Chromium's own prompt in a windowless browser). The event lets
  // the UI toast/log now and drive a real prompt later; a future allow
  // path must come back through a protocol command, never by dropping
  // these handlers.
  bool OnRequestMediaAccessPermission(
      CefRefPtr<CefBrowser> browser,
      CefRefPtr<CefFrame> frame,
      const CefString& requesting_origin,
      uint32_t requested_permissions,
      CefRefPtr<CefMediaAccessCallback> callback) override {
    SendEvent({{"event", "permission_denied"},
               {"tab", tab_id_},
               {"kind", "media"},
               {"origin", ToUtf8(requesting_origin)},
               {"permissions", MediaPermissionNames(requested_permissions)},
               {"requested", requested_permissions}});
    // Cancel, not Continue(0): for getUserMedia the allowed mask must
    // match the requested mask when granting, and Cancel is CEF's
    // documented deny path for media access.
    if (callback) callback->Cancel();
    return true;
  }
  bool OnShowPermissionPrompt(
      CefRefPtr<CefBrowser> browser,
      uint64_t prompt_id,
      const CefString& requesting_origin,
      uint32_t requested_permissions,
      CefRefPtr<CefPermissionPromptCallback> callback) override {
    SendEvent({{"event", "permission_denied"},
               {"tab", tab_id_},
               {"kind", "prompt"},
               {"prompt_id", prompt_id},
               {"origin", ToUtf8(requesting_origin)},
               {"permissions", PermissionTypeNames(requested_permissions)},
               {"requested", requested_permissions}});
    // DENY (an explicit user-action result), not IGNORE/DISMISS: the
    // page promise resolves as denied instead of hanging, and the
    // origin is recorded as denied rather than re-prompting forever.
    if (callback) callback->Continue(CEF_PERMISSION_RESULT_DENY);
    return true;
  }
  void OnDismissPermissionPrompt(CefRefPtr<CefBrowser> browser,
                                 uint64_t prompt_id,
                                 cef_permission_request_result_t result) override {
    // Fires after our own DENY above; the denial was already reported,
    // so only leave a trace in the helper log.
    fprintf(stderr, "shadow-cef: tab %d permission prompt %llu dismissed (result=%d)\n",
            tab_id_, static_cast<unsigned long long>(prompt_id),
            static_cast<int>(result));
  }

  // CefDownloadHandler: fail-closed. CEF tabs have no download manager
  // wiring yet (the downloads panel/storage are only fed by WebKit), so
  // a download must not silently land in a default directory with a
  // server-chosen name. Block at the earliest gate, report it, and let
  // a future UI opt in explicitly. Returning false from
  // OnBeforeDownload would again be style-dependent (Alloy cancels,
  // Chrome style does default download handling), so that path returns
  // true and drops the callback, which CEF documents as cancellation.
  bool CanDownload(CefRefPtr<CefBrowser> browser,
                   const CefString& url,
                   const CefString& request_method) override {
    SendEvent({{"event", "download_blocked"},
               {"tab", tab_id_},
               {"url", ToUtf8(url)},
               {"method", ToUtf8(request_method)},
               {"reason", "download_ui_unavailable"}});
    return false;
  }
  bool OnBeforeDownload(CefRefPtr<CefBrowser> browser,
                        CefRefPtr<CefDownloadItem> download_item,
                        const CefString& suggested_name,
                        CefRefPtr<CefBeforeDownloadCallback> callback) override {
    // Reached only if CanDownload was bypassed (e.g. a future
    // StartDownload command); still block, with the richer metadata.
    json event = {{"event", "download_blocked"},
                  {"tab", tab_id_},
                  {"suggested_name", ToUtf8(suggested_name)},
                  {"reason", "download_ui_unavailable"}};
    if (download_item && download_item->IsValid()) {
      event["download_id"] = download_item->GetId();
      event["url"] = ToUtf8(download_item->GetURL());
      event["mime_type"] = ToUtf8(download_item->GetMimeType());
      event["total_bytes"] = download_item->GetTotalBytes();
    }
    SendEvent(event);
    // Deliberately do not execute |callback|: destroying it unexecuted
    // cancels the download in both Alloy and Chrome style.
    return true;
  }
  void OnDownloadUpdated(CefRefPtr<CefBrowser> browser,
                         CefRefPtr<CefDownloadItem> download_item,
                         CefRefPtr<CefDownloadItemCallback> callback) override {
    if (!download_item || !download_item->IsValid() ||
        !download_item->IsInProgress()) {
      return;
    }
    // A download that is somehow already running (race, future code
    // path) gets cancelled once per id, not on every progress update.
    const uint32_t id = download_item->GetId();
    if (!blocked_download_ids_.insert(id).second) return;
    SendEvent({{"event", "download_blocked"},
               {"tab", tab_id_},
               {"download_id", id},
               {"url", ToUtf8(download_item->GetURL())},
               {"suggested_name", ToUtf8(download_item->GetSuggestedFileName())},
               {"mime_type", ToUtf8(download_item->GetMimeType())},
               {"total_bytes", download_item->GetTotalBytes()},
               {"received_bytes", download_item->GetReceivedBytes()},
               {"reason", "download_ui_unavailable"}});
    if (callback) callback->Cancel();
  }

  // CefDevToolsMessageObserver
  void OnDevToolsMethodResult(CefRefPtr<CefBrowser> browser,
                              int message_id,
                              bool success,
                              const void* result,
                              size_t result_size) override {
    auto it = pending_eval_.find(message_id);
    if (it == pending_eval_.end()) return;
    const std::string req_id = it->second;
    pending_eval_.erase(it);
    json raw = json::object();
    if (result && result_size > 0) {
      try {
        raw = json::parse(static_cast<const char*>(result),
                          static_cast<const char*>(result) + result_size);
      } catch (...) {
        raw = json::object();
      }
    }
    SendEvent({{"event", "eval_result"},
               {"tab", tab_id_},
               {"id", req_id},
               {"ok", success},
               {"result", raw}});
  }

  // Called from Engine on the UI thread.
  void Resize(int width, int height) {
    width_.store(width);
    height_.store(height);
    force_full_frame_.store(true);
    auto b = browser();
    if (b) {
      b->GetHost()->WasResized();
      b->GetHost()->Invalidate(PET_VIEW);
    }
  }
  void SetVisible(bool visible) {
    visible_.store(visible);
    // The shell drops frame updates for background tabs, so its
    // persistent buffer is stale when the tab comes back: the first
    // paint after becoming visible must be a full frame.
    if (visible) force_full_frame_.store(true);
    auto b = browser();
    if (b) {
      b->GetHost()->WasHidden(!visible);
      if (visible) b->GetHost()->Invalidate(PET_VIEW);
    }
    SendEvent({{"event", "visibility"}, {"tab", tab_id_}, {"visible", visible}});
  }
  // Focus is state, not a one-shot: remember it so a focus command that
  // arrives before OnAfterCreated is applied when the browser appears
  // instead of failing with "no such tab".
  void SetFocused(bool focused) {
    focused_.store(focused);
    has_focus_.store(true);
    auto b = browser();
    if (b) b->GetHost()->SetFocus(focused);
  }
  // Last navigate wins while creation is pending; replayed in
  // OnAfterCreated. Empty string means nothing pending.
  void SetPendingUrl(const std::string& url) {
    std::lock_guard<std::mutex> lock(pending_mutex_);
    pending_url_ = url;
  }
  void MarkClosing() { closing_.store(true); }
  bool closing() const { return closing_.load(); }
  void Eval(const std::string& id, const std::string& expression) {
    auto b = browser();
    if (!b) {
      SendEvent({{"event", "eval_result"},
                 {"tab", tab_id_},
                 {"id", id},
                 {"ok", false},
                 {"result", {{"error", "no browser"}}}});
      return;
    }
    auto params = CefDictionaryValue::Create();
    params->SetString("expression", CefString(expression));
    params->SetBool("returnByValue", true);
    params->SetBool("awaitPromise", true);
    params->SetBool("userGesture", true);
    int msg_id = b->GetHost()->ExecuteDevToolsMethod(
        0, CefString("Runtime.evaluate"), params);
    if (msg_id == 0) {
      SendEvent({{"event", "eval_result"},
                 {"tab", tab_id_},
                 {"id", id},
                 {"ok", false},
                 {"result", {{"error", "devtools unavailable"}}}});
      return;
    }
    pending_eval_[msg_id] = id;
  }

  bool closed() const { return closed_.load(); }
  uint64_t frames_sent() const { return frames_sent_.load(); }

 private:
  const int tab_id_;
  std::atomic<int> width_;
  std::atomic<int> height_;
  std::atomic<bool> visible_;
  std::atomic<bool> focused_{false};
  std::atomic<bool> has_focus_{false};
  std::atomic<bool> closing_{false};
  std::atomic<bool> closed_{false};
  std::mutex pending_mutex_;
  std::string pending_url_;
  std::atomic<uint64_t> frames_sent_{0};
  // Next paint goes out as one full-frame dirty rect (see OnPaint).
  std::atomic<bool> force_full_frame_{true};
  int renderer_limit_;
  std::mutex browser_mutex_;
  CefRefPtr<CefBrowser> browser_;
  std::map<int, std::string> pending_eval_;
  // Download ids already cancelled from OnDownloadUpdated, so progress
  // updates do not re-report/re-cancel the same download. Only touched
  // on the UI thread (all CefDownloadHandler methods run there).
  std::set<uint32_t> blocked_download_ids_;
  CefRefPtr<CefRegistration> devtools_registration_;

  IMPLEMENT_REFCOUNTING(Tab);
  DISALLOW_COPY_AND_ASSIGN(Tab);
};

std::mutex g_tabs_mutex;
std::map<int, CefRefPtr<Tab>> g_tabs;

// Process-wide switches resolved in main() from --shadow-* args / env,
// read by ShadowApp (command line) and BrowserEngine (frame rate).
std::atomic<bool> g_sandbox_enabled{true};
std::atomic<int> g_frame_rate{60};  // shell overrides with display Hz (60-1000)

int FrameRate() {
  int rate = g_frame_rate.load();
  return rate < 1 ? 1 : (rate > 1000 ? 1000 : rate);
}
std::atomic<int> g_live_browsers{0};
bool g_shutting_down = false;
bool g_shutdown_complete_sent = false;

// The tab stays in g_tabs until OnBeforeClose so a late command finds a
// closing tab (and is dropped) instead of an unknown id, and so the id
// cannot be recreated while the old browser is still tearing down. If the
// browser does not exist yet, OnAfterCreated sees the closing flag and
// closes it there; `closed` is only sent from OnBeforeClose.
void CloseBrowserOnUI(CefRefPtr<Tab> tab, bool force) {
  if (!tab) return;
  tab->MarkClosing();
  auto b = tab->browser();
  if (b) b->GetHost()->CloseBrowser(force);
}

}  // namespace

class BrowserEngine {
 public:
  void HandleLine(const std::string& line) {
    json cmd;
    try {
      cmd = json::parse(line);
    } catch (const std::exception& e) {
      SendEvent({{"event", "error"}, {"error", std::string("bad json: ") + e.what()}});
      return;
    }
    const std::string c = cmd.value("cmd", "");
    if (c == "create") {
      Create(cmd);
    } else if (c == "navigate") {
      auto tab = GetTab(cmd);
      if (!tab || tab->closing()) {
        DropCommand(cmd);
      } else if (auto b = tab->browser()) {
        b->GetMainFrame()->LoadURL(CefString(cmd.value("url", "about:blank")));
      } else {
        // Browser still being created: replay on OnAfterCreated instead
        // of dropping the navigation with a "no such tab" error.
        tab->SetPendingUrl(cmd.value("url", "about:blank"));
      }
    } else if (c == "back") {
      WithBrowser(cmd, [](CefRefPtr<CefBrowser> b) {
        if (b->CanGoBack()) b->GoBack();
      });
    } else if (c == "forward") {
      WithBrowser(cmd, [](CefRefPtr<CefBrowser> b) {
        if (b->CanGoForward()) b->GoForward();
      });
    } else if (c == "reload") {
      WithBrowser(cmd, [&](CefRefPtr<CefBrowser> b) {
        if (cmd.value("ignore_cache", false)) b->ReloadIgnoreCache();
        else b->Reload();
      });
    } else if (c == "stop") {
      WithBrowser(cmd, [](CefRefPtr<CefBrowser> b) { b->StopLoad(); });
    } else if (c == "resize") {
      auto tab = GetTab(cmd);
      if (tab && !tab->closing()) tab->Resize(cmd.value("width", 800), cmd.value("height", 600));
    } else if (c == "visibility") {
      auto tab = GetTab(cmd);
      if (tab && !tab->closing()) tab->SetVisible(cmd.value("visible", true));
    } else if (c == "focus") {
      // Stateful (see Tab::SetFocused): the GUI focuses right after
      // create, before OnAfterCreated, and may unfocus during teardown
      // after close. Neither is an error.
      auto tab = GetTab(cmd);
      if (tab && !tab->closing()) tab->SetFocused(cmd.value("focused", true));
    } else if (c == "mouse") {
      HandleMouse(cmd);
    } else if (c == "wheel") {
      HandleWheel(cmd);
    } else if (c == "touch") {
      HandleTouch(cmd);
    } else if (c == "key") {
      HandleKey(cmd);
    } else if (c == "text") {
      HandleText(cmd);
    } else if (c == "eval") {
      auto tab = GetTab(cmd);
      if (tab && !tab->closing()) {
        tab->Eval(cmd.value("id", ""), cmd.value("expr", "undefined"));
      } else {
        // Always answer eval, even for a dead tab, so callers don't hang.
        SendEvent({{"event", "eval_result"},
                   {"tab", cmd.value("tab", -1)},
                   {"id", cmd.value("id", "")},
                   {"ok", false},
                   {"result", {{"error", "no such tab"}}}});
      }
    } else if (c == "close") {
      // Idempotent; the entry is erased in OnBeforeClose, not here.
      auto tab = GetTab(cmd);
      if (tab && !tab->closing()) CloseBrowserOnUI(tab, true);
    } else if (c == "shutdown") {
      Shutdown();
    } else if (c == "ping") {
      SendEvent({{"event", "pong"}, {"ts", cmd.value("ts", 0)}});
    } else {
      SendEvent({{"event", "error"}, {"error", "unknown command: " + c}});
    }
  }

  void OnBeforeClose(int tab_id, const void* tab_identity) {
    // Erase only our own entry: never evict a different tab that happens
    // to share the id.
    auto it = g_tabs.find(tab_id);
    if (it != g_tabs.end() && it->second.get() == tab_identity) g_tabs.erase(it);
    fprintf(stderr, "shadow-cef: tab %d closed (live=%d shutting=%d)\n", tab_id, g_live_browsers.load(), (int)g_shutting_down);
    if (g_shutting_down && g_live_browsers.load() <= 0) {
      SendShutdownComplete();
      CefQuitMessageLoop();
    }
  }

  static void SendShutdownComplete() {
    if (g_shutdown_complete_sent) return;
    g_shutdown_complete_sent = true;
    SendEvent({{"event", "shutdown_complete"}});
  }

  void Shutdown() {
    if (g_shutting_down) return;
    g_shutting_down = true;
    fprintf(stderr, "shadow-cef: shutdown requested (tabs=%zu live=%d)\n", g_tabs.size(), g_live_browsers.load());
    // Copy to avoid iterator invalidation as tabs close.
    std::vector<CefRefPtr<Tab>> tabs;
    for (auto& kv : g_tabs) tabs.push_back(kv.second);
    if (tabs.empty()) {
      SendShutdownComplete();
      CefQuitMessageLoop();
      return;
    }
    // Mark every tab closing first: a browser still being created has
    // nothing to close yet, but OnAfterCreated will see the flag (or
    // g_shutting_down) and close it there, and the last OnBeforeClose
    // completes the shutdown. Quitting here would strand it.
    for (auto& tab : tabs) CloseBrowserOnUI(tab, true);
  }

 private:
  void Create(const json& cmd) {
    int tab_id = cmd.value("tab", -1);
    if (g_shutting_down) {
      SendEvent({{"event", "error"}, {"tab", tab_id}, {"error", "helper shutting down"}});
      return;
    }
    if (tab_id < 0 || g_tabs.count(tab_id)) {
      SendEvent({{"event", "error"}, {"error", "invalid or duplicate tab id"}});
      return;
    }
    std::string url = cmd.value("url", "about:blank");
    int width = std::max(1, cmd.value("width", 800));
    int height = std::max(1, cmd.value("height", 600));
    bool visible = cmd.value("visible", false);
    CefRefPtr<Tab> tab = new Tab(tab_id, width, height, visible, 2);
    g_tabs[tab_id] = tab;
    g_live_browsers.fetch_add(1);

    CefWindowInfo window_info;
    window_info.SetAsWindowless(0);
    CefBrowserSettings settings;
    // Only the foreground tab is visible (background tabs are
    // WasHidden and do not paint), so this cap is the active tab's
    // scroll/video/animation rate. 20fps was the old ceiling because
    // every frame paid a full BGRA->RGBA swap + copies; with the
    // BGRA dirty-rect path 60 is affordable and matches Chromium's
    // own BeginFrame cadence (the 75Hz panel still gets even 60fps
    // frames; external BeginFrame pacing is a later spike).
    // SHADOW_CEF_FRAME_RATE overrides for A/B measurement on the PC.
    settings.windowless_frame_rate = FrameRate();
    settings.background_color = CefColorSetARGB(255, 255, 255, 255);
    bool ok = CefBrowserHost::CreateBrowser(window_info, tab, CefString(url), settings,
                                             nullptr, nullptr);
    if (!ok) {
      g_tabs.erase(tab_id);
      g_live_browsers.fetch_sub(1);
      SendEvent({{"event", "error"}, {"tab", tab_id}, {"error", "CreateBrowser failed"}});
    }
  }

  CefRefPtr<Tab> GetTab(const json& cmd) {
    int tab_id = cmd.value("tab", -1);
    auto it = g_tabs.find(tab_id);
    return it == g_tabs.end() ? nullptr : it->second;
  }

  // A command for an unknown or closing tab is a benign lifecycle race
  // (teardown callbacks, engine switch), not a protocol error: drop it
  // and leave a trace in the helper log instead of making the UI print
  // "CEF báo lỗi: no such tab".
  static void DropCommand(const json& cmd) {
    fprintf(stderr, "shadow-cef: drop %s for unknown/closing tab %d\n",
            cmd.value("cmd", "?").c_str(), cmd.value("tab", -1));
  }

  template <typename F>
  void WithBrowser(const json& cmd, F fn) {
    auto tab = GetTab(cmd);
    if (!tab || tab->closing()) {
      DropCommand(cmd);
      return;
    }
    // Tab exists but OnAfterCreated has not fired yet: back/forward/
    // reload/stop have no history or load to act on, so dropping them
    // is correct. (navigate/focus are stateful and handled separately.)
    if (!tab->browser()) return;
    fn(tab->browser());
  }

  static uint32_t Modifiers(const json& cmd) {
    return cmd.value("modifiers", 0u);
  }

  void HandleMouse(const json& cmd) {
    std::string action = cmd.value("action", "");
    auto tab = GetTab(cmd);
    if (!tab || tab->closing() || !tab->browser()) return;
    CefMouseEvent ev;
    ev.x = cmd.value("x", 0);
    ev.y = cmd.value("y", 0);
    ev.modifiers = Modifiers(cmd);
    int button = cmd.value("button", 0);
    CefBrowserHost::MouseButtonType btn = MBT_LEFT;
    if (button == 1) btn = MBT_MIDDLE;
    else if (button == 2) btn = MBT_RIGHT;
    auto host = tab->browser()->GetHost();
    if (action == "move") {
      host->SendMouseMoveEvent(ev, false);
    } else if (action == "down") {
      host->SendMouseMoveEvent(ev, false);
      host->SendMouseClickEvent(ev, btn, false, 1);
    } else if (action == "up") {
      host->SendMouseClickEvent(ev, btn, true, 1);
    } else if (action == "click") {
      host->SendMouseMoveEvent(ev, false);
      host->SendMouseClickEvent(ev, btn, false, 1);
      host->SendMouseClickEvent(ev, btn, true, 1);
    }
  }

  void HandleWheel(const json& cmd) {
    auto tab = GetTab(cmd);
    if (!tab || tab->closing() || !tab->browser()) return;
    // SendWheelEvent (CEF 158): the deprecated SendMouseWheelEvent
    // tagged every delta precision-scrolling, so Chromium scrolled
    // 1:1 with no glide animation — the "short + jerky" feel vs
    // Chrome. Mouse notches now go as PIXEL granularity (animated
    // 120px glide, Ctrl+wheel zooms), touchpad deltas stay PRECISE
    // with BEGAN/CHANGED/ENDED phases for kinetic scrolling.
    CefWheelInputEvent ev;
    ev.size = sizeof(ev);
    ev.modifiers = Modifiers(cmd);
    ev.x = static_cast<float>(cmd.value("x", 0));
    ev.y = static_cast<float>(cmd.value("y", 0));
    ev.delta_x = static_cast<float>(cmd.value("dx", 0.0));
    ev.delta_y = static_cast<float>(cmd.value("dy", 0.0));
    ev.wheel_ticks_x = static_cast<float>(cmd.value("ticks_x", 0.0));
    ev.wheel_ticks_y = static_cast<float>(cmd.value("ticks_y", 0.0));
    const bool precise = cmd.value("precise", false);
    const bool ended = cmd.value("ended", false);
    ev.delta_units = precise ? CEF_GESTURE_SCROLL_PRECISE_PIXEL
                             : CEF_GESTURE_SCROLL_PIXEL;
    if (ended) {
      ev.phase = CEF_WHEEL_PHASE_ENDED;
      ev.momentum_phase = CEF_WHEEL_PHASE_NONE;
    } else if (precise) {
      // No explicit began signal from GDK3; CHANGED without a prior
      // BEGAN is accepted by Chromium's gesture recognizer.
      ev.phase = CEF_WHEEL_PHASE_CHANGED;
      ev.momentum_phase = CEF_WHEEL_PHASE_NONE;
    } else {
      ev.phase = CEF_WHEEL_PHASE_NONE;
      ev.momentum_phase = CEF_WHEEL_PHASE_NONE;
    }
    tab->browser()->GetHost()->SendWheelEvent(ev);
  }

  // Raw touch contacts -> Chromium gesture recognition (touch scroll
  // with momentum, pinch). The shell forwards GDK touch events 1:1;
  // `phase` is pressed|moved|released|cancelled, `id` is the GDK
  // sequence identity hashed to an int by the shell.
  void HandleTouch(const json& cmd) {
    auto tab = GetTab(cmd);
    if (!tab || tab->closing() || !tab->browser()) return;
    const std::string phase = cmd.value("phase", "");
    CefTouchEvent ev;
    ev.id = cmd.value("id", 0);
    ev.x = cmd.value("x", 0.0f);
    ev.y = cmd.value("y", 0.0f);
    ev.radius_x = 0;
    ev.radius_y = 0;
    ev.rotation_angle = 0;
    ev.pressure = phase == "released" || phase == "cancelled" ? 0.0f : 1.0f;
    ev.modifiers = Modifiers(cmd);
    ev.pointer_type = CEF_POINTER_TYPE_TOUCH;
    if (phase == "pressed") ev.type = CEF_TET_PRESSED;
    else if (phase == "moved") ev.type = CEF_TET_MOVED;
    else if (phase == "released") ev.type = CEF_TET_RELEASED;
    else if (phase == "cancelled") ev.type = CEF_TET_CANCELLED;
    else return;
    tab->browser()->GetHost()->SendTouchEvent(ev);
  }

  void SendKey(int windows_code, char16_t ch, uint32_t modifiers, bool include_down) {
    if (windows_code == 0) return;
    CefKeyEvent down;
    down.type = KEYEVENT_RAWKEYDOWN;
    down.modifiers = modifiers;
    down.windows_key_code = windows_code;
    down.native_key_code = windows_code;
    down.focus_on_editable_field = 1;
    if (include_down) g_current_host->SendKeyEvent(down);
    if (ch != 0 && (modifiers & (EVENTFLAG_CONTROL_DOWN | EVENTFLAG_ALT_DOWN)) == 0) {
      CefKeyEvent chr;
      chr.type = KEYEVENT_CHAR;
      chr.modifiers = modifiers;
      chr.windows_key_code = windows_code;
      chr.native_key_code = windows_code;
      chr.character = ch;
      chr.unmodified_character = ch;
      chr.focus_on_editable_field = 1;
      g_current_host->SendKeyEvent(chr);
    }
    CefKeyEvent up;
    up.type = KEYEVENT_KEYUP;
    up.modifiers = modifiers;
    up.windows_key_code = windows_code;
    up.native_key_code = windows_code;
    up.focus_on_editable_field = 1;
    g_current_host->SendKeyEvent(up);
  }

  CefRefPtr<CefBrowserHost> g_current_host;

  void HandleKey(const json& cmd) {
    auto tab = GetTab(cmd);
    if (!tab || tab->closing() || !tab->browser()) return;
    const std::string key = cmd.value("key", "");
    int code = KeyCodeForName(key);
    if (code == 0) return;
    g_current_host = tab->browser()->GetHost();
    uint32_t mods = Modifiers(cmd);
    char16_t ch = CharForSpecialKey(key);
    // For Backspace/Delete/Enter/Tab etc. Chromium expects RAWKEYDOWN with a
    // well-known virtual key code; printable keys carry their character.
    bool char_event = true;
    if (!IsPrintableKey(key) && key != "Enter" && key != "Tab" && key != "Backspace" &&
        key != "Escape" && key != "Space") {
      char_event = false;
    }
    if (!char_event) ch = 0;
    SendKey(code, ch, mods, true);
  }

  void HandleText(const json& cmd) {
    auto tab = GetTab(cmd);
    if (!tab || tab->closing() || !tab->browser()) return;
    g_current_host = tab->browser()->GetHost();
    std::string text = cmd.value("text", "");
    if (text.empty()) return;
    auto send_unit = [&](char16_t unit) {
      CefKeyEvent chr;
      chr.type = KEYEVENT_CHAR;
      chr.windows_key_code = unit;
      chr.native_key_code = unit;
      chr.character = unit;
      chr.unmodified_character = unit;
      chr.focus_on_editable_field = 1;
      g_current_host->SendKeyEvent(chr);
    };
    // Decode UTF-8 into UTF-16 code units so Vietnamese (and other non-ASCII)
    // input reaches editable fields correctly.
    size_t i = 0;
    while (i < text.size()) {
      unsigned char c = static_cast<unsigned char>(text[i]);
      uint32_t cp = 0;
      int extra = 0;
      if (c < 0x80) { cp = c; extra = 0; }
      else if ((c & 0xE0) == 0xC0) { cp = c & 0x1F; extra = 1; }
      else if ((c & 0xF0) == 0xE0) { cp = c & 0x0F; extra = 2; }
      else if ((c & 0xF8) == 0xF0) { cp = c & 0x07; extra = 3; }
      else { ++i; continue; }
      if (i + static_cast<size_t>(extra) >= text.size()) break;
      bool ok = true;
      for (int k = 1; k <= extra; ++k) {
        unsigned char cc = static_cast<unsigned char>(text[i + k]);
        if ((cc & 0xC0) != 0x80) { ok = false; break; }
        cp = (cp << 6) | (cc & 0x3F);
      }
      i += static_cast<size_t>(extra) + 1;
      if (!ok || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) continue;
      if (cp <= 0xFFFF) {
        send_unit(static_cast<char16_t>(cp));
      } else {
        cp -= 0x10000;
        send_unit(static_cast<char16_t>(0xD800 + (cp >> 10)));
        send_unit(static_cast<char16_t>(0xDC00 + (cp & 0x3FF)));
      }
    }
  }
};

BrowserEngine g_browser_engine;

void NotifyTabClosed(int tab_id, const void* tab_identity) {
  g_live_browsers.fetch_sub(1);
  g_browser_engine.OnBeforeClose(tab_id, tab_identity);
}

bool IsShuttingDown() { return g_shutting_down; }

class ShadowBrowserProcessHandler : public CefBrowserProcessHandler {
 public:
  void OnContextInitialized() override {
    // Report the effective sandbox/frame-rate so the shell (and
    // doctor) never has to guess which mode the helper actually
    // started in.
    SendEvent({{"event", "ready"},
               {"version", "158.0.7"},
               {"pid", getpid()},
               {"sandbox", g_sandbox_enabled.load()},
               {"frame_rate", FrameRate()}});
  }
  // A second launch against the same CEF profile (user reopening
  // Trivane while it runs) must not let Chromium's default
  // singleton handling create its own top-level window — that is
  // the stray "Chromium-browser" dock icon. The Rust shell owns
  // windows; swallow the relaunch here.
  bool OnAlreadyRunningAppRelaunch(
      CefRefPtr<CefCommandLine> command_line,
      const CefString& current_directory) override {
    fprintf(stderr, "shadow-cef: relaunch swallowed (shell owns windows)\n");
    return true;
  }
  void OnScheduleMessagePumpWork(int64_t delay_ms) override {}
  IMPLEMENT_REFCOUNTING(ShadowBrowserProcessHandler);
};

class ShadowApp : public CefApp {
 public:
  ShadowApp() : handler_(new ShadowBrowserProcessHandler()) {}

  CefRefPtr<CefBrowserProcessHandler> GetBrowserProcessHandler() override {
    return handler_;
  }

  void OnBeforeCommandLineProcessing(const CefString& process_type,
                                     CefRefPtr<CefCommandLine> command_line) override {
    if (!process_type.empty()) return;
    // Sandbox ON by default: namespace-sandbox conditions verified
    // on PhiShadow's PC (userns open, AppArmor inactive on XanMod —
    // docs/CEF-SANDBOX-VERIFICATION.md), and Chromium aborts
    // fail-closed when no backend exists instead of running
    // unsandboxed. Explicit opt-out only (--shadow-sandbox=off /
    // SHADOW_CEF_NO_SANDBOX=1); never auto-retry with no-sandbox.
    // Stock Ubuntu additionally needs an AppArmor userns profile in
    // the .deb (packaging follow-up).
    if (!g_sandbox_enabled.load()) {
      command_line->AppendSwitch("no-sandbox");
    }
    if (gpu_acceleration_) {
      // Hardware path on the *system* Mesa (nothing GPU is bundled):
      // ANGLE over GL-EGL (radeonsi/iris GLES), GPU rasterization, and
      // VA-API video decode where the silicon supports it (Oland:
      // H.264/MPEG2 only — VP9/AV1 stay CPU-decoded, that is a
      // hardware limit, not a flag). OSR frames still come back as
      // CPU buffers via OnPaint; compositing/raster/WebGL/decode move
      // to the GPU process. Verified on PhiShadow's R7 430 (Mesa
      // 26.3.2): WebGL renderer is ANGLE/Mesa, no GPU-process crash.
      // Keep in sync with cef_gpu_switches() in engines/mod.rs.
      command_line->AppendSwitchWithValue("use-angle", "gl-egl");
      command_line->AppendSwitch("enable-gpu-rasterization");
      command_line->AppendSwitchWithValue(
          "enable-features",
          "VaapiVideoDecoder,VaapiVideoEncoder,"
          "AcceleratedVideoDecodeLinuxGL,"
          "AcceleratedVideoDecodeLinuxZeroCopyGL");
    } else {
      // Software OSR fallback (gpu_acceleration_enabled=0): no GPU
      // process work, deterministic frames, WebGL unavailable. This
      // was the only mode before the GPU switch existed.
      command_line->AppendSwitch("disable-gpu");
      command_line->AppendSwitch("disable-gpu-compositing");
    }
    // Network: QUIC/HTTP3 on (Chromium QUIC congestion control is
    // BBR-based in the QUIC stack; TCP congestion control itself is
    // the kernel's — BBR/BBRv3 cannot be bundled by a browser).
    // Pin Chromium's window identity to Trivane: any native window
    // Chromium creates (extension pages, dialogs, relaunch) must
    // carry WM_CLASS/app_id "shadowbrowser" so GNOME groups it
    // under the Trivane dock icon instead of showing a separate
    // "Chromium-browser" entry (PhiShadow report 23/12/2026).
    command_line->AppendSwitchWithValue("class", "shadowbrowser");
    command_line->AppendSwitchWithValue("name", "Trivane");
    command_line->AppendSwitch("enable-quic");
    command_line->AppendSwitch("disable-dev-shm-usage");
    command_line->AppendSwitch("disable-background-networking");
    command_line->AppendSwitch("disable-component-update");
    command_line->AppendSwitch("disable-default-apps");
    command_line->AppendSwitch("disable-sync");
    command_line->AppendSwitch("metrics-recording-only");
    // Audio must stay enabled: mute-audio here silenced every Chromium tab
    // (PhiShadow report 22/12/2026, only WebKit had sound).
    command_line->AppendSwitchWithValue("autoplay-policy", "no-user-gesture-required");
    command_line->AppendSwitch("process-per-site");
    command_line->AppendSwitchWithValue("renderer-process-limit",
                                        std::to_string(renderer_limit_));
    command_line->AppendSwitchWithValue(
        "disable-features",
        "SpareRendererForSitePerProcess,CalculateNativeWinOcclusion,TranslateUI,"
        "BackForwardCache,MediaRouter");
    const char* exts = getenv("SHADOW_CEF_EXTENSIONS");
    if (exts && *exts) {
      command_line->AppendSwitchWithValue("load-extension", exts);
      command_line->AppendSwitchWithValue("disable-extensions-except", exts);
    }
  }

  void SetRendererLimit(int limit) { renderer_limit_ = limit; }
  void SetGpuAcceleration(bool enabled) { gpu_acceleration_ = enabled; }

 private:
  int renderer_limit_ = 2;
  // Default ON, matching the persisted gpu_acceleration_enabled key;
  // the shell always passes --shadow-gpu=on|off explicitly.
  bool gpu_acceleration_ = true;
  CefRefPtr<ShadowBrowserProcessHandler> handler_;
  IMPLEMENT_REFCOUNTING(ShadowApp);
};

namespace {
std::atomic<bool> g_stdin_closed{false};
}

int main(int argc, char** argv) {
  // Never die from a broken protocol pipe; the reader thread handles EOF.
  signal(SIGPIPE, SIG_IGN);

  std::string cache_root;
  std::string resources_dir;
  std::string locales_dir;
  std::string log_file;
  std::string subprocess_path;
  int renderer_limit = 2;
  bool gpu_acceleration = true;
  std::vector<std::string> extension_dirs;
  for (int i = 1; i < argc; ++i) {
    std::string a = argv[i];
    auto value = [&](const std::string& prefix) -> std::string {
      return a.rfind(prefix, 0) == 0 ? a.substr(prefix.size()) : "";
    };
    if (a.rfind("--shadow-cache=", 0) == 0) cache_root = value("--shadow-cache=");
    else if (a.rfind("--shadow-resources=", 0) == 0) resources_dir = value("--shadow-resources=");
    else if (a.rfind("--shadow-locales=", 0) == 0) locales_dir = value("--shadow-locales=");
    else if (a.rfind("--shadow-log=", 0) == 0) log_file = value("--shadow-log=");
    else if (a.rfind("--renderer-process-limit=", 0) == 0) {
      try { renderer_limit = std::stoi(value("--renderer-process-limit=")); } catch (...) {}
    } else if (a.rfind("--shadow-extension=", 0) == 0) {
      extension_dirs.push_back(value("--shadow-extension="));
    } else if (a.rfind("--shadow-gpu=", 0) == 0) {
      std::string v = value("--shadow-gpu=");
      gpu_acceleration = !(v == "off" || v == "0" || v == "false");
    } else if (a.rfind("--shadow-sandbox=", 0) == 0) {
      std::string v = value("--shadow-sandbox=");
      g_sandbox_enabled.store(v == "on" || v == "1" || v == "true");
    } else if (a.rfind("--shadow-frame-rate=", 0) == 0) {
      try { g_frame_rate.store(std::stoi(value("--shadow-frame-rate="))); } catch (...) {}
    }
  }
  // Env fallbacks for manual A/B runs of the helper; the shell
  // passes explicit --shadow-* args, which win over env.
  {
    bool sandbox_arg = false, rate_arg = false;
    for (int i = 1; i < argc; ++i) {
      std::string a = argv[i];
      if (a.rfind("--shadow-sandbox=", 0) == 0) sandbox_arg = true;
      if (a.rfind("--shadow-frame-rate=", 0) == 0) rate_arg = true;
    }
    if (!sandbox_arg) {
      const char* off = getenv("SHADOW_CEF_NO_SANDBOX");
      const char* v = getenv("SHADOW_CEF_SANDBOX");
      if ((off && (*off == '1' || std::string(off) == "on")) ||
          (v && (*v == '0' || std::string(v) == "off"))) {
        g_sandbox_enabled.store(false);
        fprintf(stderr,
                "shadow-cef: WARNING sandbox OFF by explicit opt-out\n");
      }
    }
    if (!rate_arg) {
      const char* v = getenv("SHADOW_CEF_FRAME_RATE");
      if (v && *v) {
        try { g_frame_rate.store(std::stoi(v)); } catch (...) {}
      }
    }
  }
  if (renderer_limit < 1) renderer_limit = 1;

  CefMainArgs main_args(argc, argv);
  CefRefPtr<ShadowApp> app(new ShadowApp());
  app->SetRendererLimit(renderer_limit);
  app->SetGpuAcceleration(gpu_acceleration);

  int exit_code = CefExecuteProcess(main_args, app, nullptr);
  if (exit_code >= 0) return exit_code;

  char exe_buf[4096];
  ssize_t exe_len = readlink("/proc/self/exe", exe_buf, sizeof(exe_buf) - 1);
  if (exe_len > 0) {
    exe_buf[exe_len] = '\0';
    subprocess_path = exe_buf;
  }
  if (cache_root.empty()) {
    const char* home = getenv("XDG_CACHE_HOME");
    cache_root = std::string(home && *home ? home : "/tmp") + "/shadowbrowser-cef";
  }
  if (log_file.empty()) log_file = cache_root + "/cef.log";

  CefSettings settings;
  settings.no_sandbox = !g_sandbox_enabled.load();
  settings.windowless_rendering_enabled = true;
  settings.command_line_args_disabled = false;
  settings.log_severity = LOGSEVERITY_WARNING;
  settings.background_color = 0xFFFFFFFF;
  CefString(&settings.root_cache_path).FromString(cache_root);
  CefString(&settings.cache_path).FromString(cache_root + "/profile");
  CefString(&settings.log_file).FromString(log_file);
  if (!resources_dir.empty()) CefString(&settings.resources_dir_path).FromString(resources_dir);
  if (!locales_dir.empty()) CefString(&settings.locales_dir_path).FromString(locales_dir);
  if (!subprocess_path.empty()) CefString(&settings.browser_subprocess_path).FromString(subprocess_path);
  CefString(&settings.locale).FromString("en-US");
  CefString(&settings.accept_language_list).FromString("vi-VN,vi,en-US,en");

  // Propagate configured extension paths before CEF parses the command line.
  // OnBeforeCommandLineProcessing runs during CefInitialize, so stash them on
  // the global command line object via an environment handoff consumed in the
  // override below.
  if (!extension_dirs.empty()) {
    std::string joined;
    for (const auto& d : extension_dirs) {
      if (!joined.empty()) joined += ",";
      joined += d;
    }
    setenv("SHADOW_CEF_EXTENSIONS", joined.c_str(), 1);
  } else {
    unsetenv("SHADOW_CEF_EXTENSIONS");
  }

  if (!CefInitialize(main_args, settings, app, nullptr)) {
    fprintf(stderr, "shadow-cef: CefInitialize failed\n");
    SendEvent({{"event", "fatal"}, {"error", "CefInitialize failed"}});
    return 2;
  }

  std::thread reader([]() {
    std::string line;
    while (std::getline(std::cin, line)) {
      if (line.empty()) continue;
      CefPostTask(TID_UI, base::BindOnce([](std::string l) {
                     g_browser_engine.HandleLine(l);
                   }, std::move(line)));
    }
    g_stdin_closed.store(true);
    CefPostTask(TID_UI, base::BindOnce([]() { g_browser_engine.Shutdown(); }));
  });
  reader.detach();

  CefRunMessageLoop();
  CefShutdown();
  // Detached stdin reader thread and CEF child processes must not keep the
  // helper alive after an orderly shutdown.
  _exit(0);
}
