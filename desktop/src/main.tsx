import React from "react";
import ReactDOM from "react-dom/client";
// 本地打包字体(离线可用):Chakra Petch 用于品牌字标,IBM Plex Mono 用于地址和流量读数。
import "@fontsource/chakra-petch/500.css";
import "@fontsource/chakra-petch/600.css";
import "@fontsource/chakra-petch/700.css";
import "@fontsource/ibm-plex-mono/400.css";
import "@fontsource/ibm-plex-mono/500.css";
import App from "./App";
import { refreshWindowShadow, windowCornerRadius } from "./api";
import "./styles.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);

// 卡片圆角跟随系统窗口投影的形状（macOS 18px、Win11 8px、Win10 直角），见 window_shape.rs。
// 设好圆角并完成首帧绘制（两次 rAF）后，让 macOS 按圆角卡片重新计算投影；其他平台为空操作。
void windowCornerRadius()
  .then((radius) => {
    if (radius !== null) {
      document.documentElement.style.setProperty("--window-radius", `${radius}px`);
    }
  })
  .catch(() => undefined)
  .finally(() =>
    requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        void refreshWindowShadow().catch(() => undefined);
      }),
    ),
  );
