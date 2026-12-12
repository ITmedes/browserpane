import { describe, expect, it, vi } from 'vitest';
import { FileTransferDomBindings } from '../file-transfer/dom-bindings.js';

function drag(type: string, dataTransfer: unknown): DragEvent {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'dataTransfer', { value: dataTransfer });
  return event as DragEvent;
}

describe('file drop boundaries', () => {
  it.each(['dragenter', 'dragover', 'dragleave', 'drop'])('leaves non-file and disabled %s untouched', (type) => {
    const container = document.createElement('div');
    const onFilesSelected = vi.fn();
    const binding = new FileTransferDomBindings({ container, enabled: true, onFilesSelected });
    for (const data of [null, { types: ['text/plain'] }, { types: [] }]) {
      const event = drag(type, data);
      container.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(false);
    }
    binding.setEnabled(false);
    const disabled = drag(type, { types: ['Files'], files: [new File(['test'], 'test.txt')] });
    container.dispatchEvent(disabled);
    expect(disabled.defaultPrevented).toBe(false);
    expect(onFilesSelected).not.toHaveBeenCalled();
    binding.destroy();
  });

  it('handles nested drags, empty drops, file selection, and teardown without leaking events', () => {
    const container = document.createElement('div');
    const onFilesSelected = vi.fn();
    const binding = new FileTransferDomBindings({ container, enabled: true, onFilesSelected });
    const data = { types: ['Files'], dropEffect: '', files: null as File[] | null };
    for (const type of ['dragenter', 'dragenter', 'dragover', 'dragleave', 'dragleave', 'dragleave', 'drop']) {
      const event = drag(type, data);
      container.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
    }
    expect(data.dropEffect).toBe('copy');
    expect(onFilesSelected).not.toHaveBeenCalled();
    data.files = [new File(['test'], 'test.txt')];
    container.dispatchEvent(drag('drop', data));
    expect(onFilesSelected).toHaveBeenLastCalledWith(data.files);
    const input = container.querySelector('input')!;
    Object.defineProperty(input, 'files', { configurable: true, value: null });
    input.dispatchEvent(new Event('change'));
    expect(onFilesSelected).toHaveBeenCalledTimes(1);
    Object.defineProperty(input, 'files', { value: data.files });
    input.dispatchEvent(new Event('change'));
    expect(onFilesSelected).toHaveBeenCalledTimes(2);
    const click = vi.spyOn(input, 'click').mockImplementation(() => {});
    binding.setEnabled(false); binding.promptUpload();
    expect(click).not.toHaveBeenCalled();
    binding.setEnabled(true); binding.promptUpload();
    expect(click).toHaveBeenCalledOnce();
    input.remove(); binding.destroy(); binding.destroy(); binding.setEnabled(true); binding.promptUpload();
    container.dispatchEvent(drag('drop', data));
    expect(onFilesSelected).toHaveBeenCalledTimes(2);
  });
});
