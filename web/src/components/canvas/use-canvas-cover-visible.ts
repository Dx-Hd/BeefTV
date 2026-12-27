import { useEffect, useRef, useState } from "react";

/** Render the tile immediately. Resolve storage keys only as the cover nears the viewport. */
export function useCanvasCoverVisible() {
    const ref = useRef<HTMLDivElement>(null);
    const [visible, setVisible] = useState(false);
    useEffect(() => {
        const node = ref.current;
        if (!node || typeof IntersectionObserver === "undefined") { setVisible(true); return; }
        const observer = new IntersectionObserver((entries) => {
            if (!entries.some((entry) => entry.isIntersecting)) return;
            setVisible(true);
            observer.disconnect();
        }, { rootMargin: "96px 0px" });
        observer.observe(node);
        return () => observer.disconnect();
    }, []);
    return { ref, visible };
}
