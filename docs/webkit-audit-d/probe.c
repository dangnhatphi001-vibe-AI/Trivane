/* ShadowBrowser WebKitGTK baseline probe (agent D, 2026-12-22).
 * Standalone: does NOT touch the app. Mirrors start_webkit() settings
 * (webkit_engine.rs) then measures rAF fps during synthetic scroll +
 * transform animation, WebGL renderer, codec support, child processes.
 * Env knobs: PROBE_SANDBOX=1, PROBE_HW=always|never|ondemand,
 *            PROBE_SMOOTH=0|1, PROBE_SECONDS=n (default 3)
 * Build/run: see README in this directory. */
#include <gtk/gtk.h>
#include <webkit2/webkit2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *PAGE =
"<!doctype html><meta charset=utf-8><style>"
"body{margin:0;font:16px sans-serif} .row{height:120px;padding:8px;"
"background:linear-gradient(90deg,#dde,#aaf)} #box{position:fixed;top:0;left:0;"
"width:200px;height:200px;background:#f60;will-change:transform}</style>"
"<div id=box></div><script>"
"for(let i=0;i<200;i++){let d=document.createElement('div');d.className='row';"
"d.textContent='row '+i+' Lorem ipsum dolor sit amet consectetur';document.body.append(d)}"
"const gl=document.createElement('canvas').getContext('webgl2')||"
"document.createElement('canvas').getContext('webgl');"
"let renderer='no-webgl',glver='';"
"if(gl){let e=gl.getExtension('WEBGL_debug_renderer_info');"
"renderer=e?gl.getParameter(e.UNMASKED_RENDERER_WEBGL):gl.getParameter(gl.RENDERER);"
"glver=gl.getParameter(gl.VERSION)}"
"const v=document.createElement('video');"
"const codecs={h264:v.canPlayType('video/mp4; codecs=\"avc1.640028\"'),"
"vp9:v.canPlayType('video/webm; codecs=\"vp9\"'),"
"av1:v.canPlayType('video/mp4; codecs=\"av01.0.05M.08\"'),"
"hevc:v.canPlayType('video/mp4; codecs=\"hvc1.1.6.L93.B0\"')};"
"const mse={h264:!!window.MediaSource&&MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.640028\"'),"
"vp9:!!window.MediaSource&&MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"'),"
"av1:!!window.MediaSource&&MediaSource.isTypeSupported('video/mp4; codecs=\"av01.0.05M.08\"')};"
"let frames=[],last=performance.now(),t0=last;const DUR=window.__secs*1000;"
"function tick(t){frames.push(t-last);last=t;"
"document.getElementById('box').style.transform='translateX('+((t/4)%600)+'px) rotate('+(t/20%360)+'deg)';"
"window.scrollTo(0,(t*0.6)%8000);"
"if(t-t0<DUR)requestAnimationFrame(tick);else{"
"frames=frames.slice(5).sort((a,b)=>a-b);"
"const q=p=>frames[Math.min(frames.length-1,Math.floor(p*frames.length))];"
"const mean=frames.reduce((a,b)=>a+b,0)/frames.length;"
"window.webkit.messageHandlers.probe.postMessage(JSON.stringify({"
"renderer,glver,codecs,mse,dpr:devicePixelRatio,"
"frames:frames.length,mean_ms:+mean.toFixed(2),fps:+(1000/mean).toFixed(1),"
"p50:+q(.5).toFixed(2),p95:+q(.95).toFixed(2),p99:+q(.99).toFixed(2),"
"max:+frames[frames.length-1].toFixed(2),"
"dropped20:frames.filter(f=>f>20).length}))}}"
"requestAnimationFrame(tick);</script>";

static void on_msg(WebKitUserContentManager *m, WebKitJavascriptResult *r, gpointer u) {
  (void)m; (void)u;
  JSCValue *v = webkit_javascript_result_get_js_value(r);
  char *s = jsc_value_to_string(v);
  printf("RESULT %s\n", s); fflush(stdout);
  /* child processes of this probe (web/network/gpu) */
  char cmd[128];
  snprintf(cmd, sizeof cmd, "ps --ppid %d -o pid,comm,rss --no-headers; "
           "pgrep -a -P %d | head -5", (int)getpid(), (int)getpid());
  printf("CHILDREN:\n"); fflush(stdout);
  if (system(cmd)) {}
  gtk_main_quit();
}

int main(int argc, char **argv) {
  gtk_init(&argc, &argv);
  printf("webkit %u.%u.%u gtk %u.%u.%u\n", webkit_get_major_version(),
         webkit_get_minor_version(), webkit_get_micro_version(),
         gtk_major_version, gtk_minor_version, gtk_micro_version);

  WebKitWebContext *ctx = webkit_web_context_get_default();
  printf("sandbox_default=%d cache_model=%d process_model=%d web_process_limit=%u\n",
         webkit_web_context_get_sandbox_enabled(ctx),
         webkit_web_context_get_cache_model(ctx),
         webkit_web_context_get_process_model(ctx),
         webkit_web_context_get_web_process_count_limit(ctx));
  const char *sb = getenv("PROBE_SANDBOX");
  if (sb && !strcmp(sb, "1")) {
    webkit_web_context_set_sandbox_enabled(ctx, TRUE);
    printf("sandbox_after_set=%d\n", webkit_web_context_get_sandbox_enabled(ctx));
  }

  WebKitSettings *st = webkit_settings_new();
  printf("defaults hw_policy=%d webgl=%d smooth_scroll=%d accel2d=%d canvas_accel=%d "
         "page_cache=%d back_fwd_gesture=%d dns_prefetch=%d encrypted_media=%d "
         "webrtc=%d media_capabilities=%d offline_cache=%d hyperlink_audit=%d "
         "xss_auditor=%d site_quirks=%d file_access_from_file=%d universal_file=%d "
         "top_nav_data=%d js_clipboard=%d fullscreen=%d\n",
    webkit_settings_get_hardware_acceleration_policy(st),
    webkit_settings_get_enable_webgl(st),
    webkit_settings_get_enable_smooth_scrolling(st),
    webkit_settings_get_enable_accelerated_2d_canvas(st),
    webkit_settings_get_enable_2d_canvas_acceleration(st),
    webkit_settings_get_enable_page_cache(st),
    webkit_settings_get_enable_back_forward_navigation_gestures(st),
    webkit_settings_get_enable_dns_prefetching(st),
    webkit_settings_get_enable_encrypted_media(st),
    webkit_settings_get_enable_webrtc(st),
    webkit_settings_get_enable_media_capabilities(st),
    webkit_settings_get_enable_offline_web_application_cache(st),
    webkit_settings_get_enable_hyperlink_auditing(st),
    webkit_settings_get_enable_xss_auditor(st),
    webkit_settings_get_enable_site_specific_quirks(st),
    webkit_settings_get_allow_file_access_from_file_urls(st),
    webkit_settings_get_allow_universal_access_from_file_urls(st),
    webkit_settings_get_allow_top_navigation_to_data_urls(st),
    webkit_settings_get_javascript_can_access_clipboard(st),
    webkit_settings_get_enable_fullscreen(st));

  /* mirror start_webkit() */
  webkit_settings_set_enable_javascript(st, TRUE);
  webkit_settings_set_enable_html5_local_storage(st, TRUE);
  webkit_settings_set_enable_html5_database(st, TRUE);
  webkit_settings_set_enable_media(st, TRUE);
  webkit_settings_set_enable_media_stream(st, TRUE);
  webkit_settings_set_enable_mediasource(st, TRUE);
  webkit_settings_set_enable_webaudio(st, TRUE);
  const char *hw = getenv("PROBE_HW");
  WebKitHardwareAccelerationPolicy pol = WEBKIT_HARDWARE_ACCELERATION_POLICY_ALWAYS;
  if (hw && !strcmp(hw, "never")) pol = WEBKIT_HARDWARE_ACCELERATION_POLICY_NEVER;
  if (hw && !strcmp(hw, "ondemand")) pol = WEBKIT_HARDWARE_ACCELERATION_POLICY_ON_DEMAND;
  webkit_settings_set_hardware_acceleration_policy(st, pol);
  webkit_settings_set_enable_webgl(st, pol != WEBKIT_HARDWARE_ACCELERATION_POLICY_NEVER);
  const char *sm = getenv("PROBE_SMOOTH");
  if (sm) webkit_settings_set_enable_smooth_scrolling(st, !strcmp(sm, "1"));
  webkit_settings_set_media_playback_requires_user_gesture(st, FALSE);
  webkit_settings_set_javascript_can_open_windows_automatically(st, FALSE);
  webkit_settings_set_enable_developer_extras(st, FALSE);
  printf("applied hw_policy=%d smooth_scroll=%d\n",
         webkit_settings_get_hardware_acceleration_policy(st),
         webkit_settings_get_enable_smooth_scrolling(st));

  WebKitUserContentManager *ucm = webkit_user_content_manager_new();
  webkit_user_content_manager_register_script_message_handler(ucm, "probe");
  g_signal_connect(ucm, "script-message-received::probe", G_CALLBACK(on_msg), NULL);
  const char *secs = getenv("PROBE_SECONDS");
  char *init = g_strdup_printf("window.__secs=%s;", secs ? secs : "3");
  webkit_user_content_manager_add_script(ucm, webkit_user_script_new(
      init, WEBKIT_USER_CONTENT_INJECT_TOP_FRAME,
      WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_START, NULL, NULL));

  GtkWidget *win = gtk_window_new(GTK_WINDOW_TOPLEVEL);
  gtk_window_set_default_size(GTK_WINDOW(win), 1280, 800);
  WebKitWebView *view = WEBKIT_WEB_VIEW(g_object_new(WEBKIT_TYPE_WEB_VIEW,
      "settings", st, "user-content-manager", ucm, "web-context", ctx, NULL));
  gtk_container_add(GTK_CONTAINER(win), GTK_WIDGET(view));
  gtk_widget_show_all(win);
  webkit_web_view_load_html(view, PAGE, "https://probe.invalid/");
  g_timeout_add_seconds(30, (GSourceFunc)gtk_main_quit, NULL);
  gtk_main();
  return 0;
}
