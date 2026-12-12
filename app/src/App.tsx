import { Shell } from "./shell/Shell";
import "./styles/global.css";

/**
 * The app has one screen of its own (hestia #1833): connect to a daemon and unlock the
 * identity vault. Everything after that is the daemon's own dashboard, shown in this window.
 * The pages that used to live here (src/pages/*) are no longer imported and are not built.
 */
export default function App() {
  return <Shell />;
}
