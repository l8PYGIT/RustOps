import './app.css';
import { mount } from 'svelte';
import App from './App.svelte';

const target = document.getElementById('app');
if (!target) {
  throw new Error('Root element #app not found');
}

const isDevBreakUi =
  import.meta.env.DEV &&
  typeof window !== 'undefined' &&
  new URLSearchParams(window.location.search).has('break_ui');

if (isDevBreakUi) {
  void import('./dev/DevBreakHarness.svelte').then(({ default: DevBreakHarness }) => {
    mount(DevBreakHarness, { target });
  });
} else {
  mount(App, { target });
}
