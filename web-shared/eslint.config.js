// The shared web code is linted with the cockpit's rules (TypeScript, React
// hooks, react-refresh). The cockpit's i18n literal-string block names cockpit
// screen paths only, so it is left out here.
import cockpit from "../cockpit/eslint.config.js";

export default cockpit.filter((block) => !block.plugins?.i18next);
