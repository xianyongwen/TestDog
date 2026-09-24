import ReactDOM from 'react-dom/client';
import { App as AntApp } from 'antd';
import { StyleProvider } from '@ant-design/cssinjs';
import { invoke, isTauri } from '@tauri-apps/api/core';
import './i18n';
import App from './App';
import { setApiBase } from './api/client';
import { applyTheme, resolveMode, getStoredMode } from './theme';
import './tailwind.css';
import './style.scss'

// 渲染前写入 <html data-theme>，避免 dark 下首帧白闪
applyTheme(resolveMode(getStoredMode()));

// 桌面端生产包：Rust 启动时已探测好可用端口（4123 可能被占用或被 Windows
// 保留端口段禁用），渲染前写回 apiBase，保证首屏请求即打对端口；
// 探测失败回落默认 4123（与旧行为一致）。
async function resolveBackendPort() {
  if (import.meta.env.DEV || !isTauri()) return;
  try {
    const port = await invoke<number>('backend_port');
    setApiBase(`http://127.0.0.1:${port}`);
  } catch {
    /* 保持默认 4123 */
  }
}

async function bootstrap() {
  await resolveBackendPort();
  ReactDOM.createRoot(document.getElementById('root')!).render(
    <StyleProvider layer>
      {/* layer 模式：antd 的 cssinjs 样式进入 @layer antd，让 Tailwind utilities 优先级更高 */}
      <AntApp>
        <App />
      </AntApp>
    </StyleProvider>,
  );
}

void bootstrap();
