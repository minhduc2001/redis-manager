import { writable } from 'svelte/store';

/** Tabs of the right-hand panel. Feature panels register here. */
export type RightPanelTab = 'detail' | 'console' | 'memory' | 'queues';

export const rightPanelTab = writable<RightPanelTab>('detail');
