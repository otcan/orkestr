const META = 'orkestr-ui-build';
const HEADER = 'x-orkestr-ui-build';
const HEAD_LIMIT = 4096;

export function validBuild(value) {
    return typeof value === 'string' && (value.length === 33 || value.length === 64)
        && /^(?:[0-9a-f]{16}-[0-9a-f]{16}|[0-9a-f]{64})$/.test(value);
}

async function buildFromHead(response) {
    // A front proxy may select the UI independently of the backend. Its
    // bootstrap has the version in the head even without a custom header.
    const reader = response.body?.getReader();
    if (!reader) return null;
    try {
        const decoder = new TextDecoder();
        let head = '', remaining = HEAD_LIMIT;
        const meta = new RegExp(`<meta name="${META}" content="([^"]+)">`);
        while (remaining > 0) {
            const { value, done } = await reader.read();
            if (done) break;
            head += decoder.decode(value.subarray(0, remaining), { stream: true });
            const id = meta.exec(head)?.[1];
            if (id !== undefined) return validBuild(id) ? id : null;
            remaining -= value.length;
        }
        return null;
    } finally {
        await reader.cancel();
    }
}

export async function publishedUiBuild(fetcher = globalThis.fetch) {
    try {
        const response = await fetcher('/', {
            cache: 'no-store', credentials: 'same-origin', redirect: 'error',
            headers: { Accept: 'text/html' }, signal: AbortSignal.timeout(5000),
        });
        const id = response.headers.get(HEADER);
        const html = response.headers.get('content-type')?.split(';')[0].trim() === 'text/html';
        if (response.status !== 200 || !html || id !== null) {
            await response.body?.cancel();
            return response.status === 200 && html && validBuild(id) ? id : null;
        }
        return await buildFromHead(response);
    } catch {
        return null;
    }
}
