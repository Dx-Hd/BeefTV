import { useEffect, useState } from "react";
import { Texture, TextureLoader } from "three";

import { useTeamCanvasMediaUrl } from "@/components/cached-resource-image";
import { resolveDirectorDisplay } from "@/lib/canvas/director/director-recovery";
import type { DirectorObject } from "@/types/director";

export function DirectorBillboard({ object, selected }: { object: DirectorObject; selected: boolean }) {
    const [loaded, setLoaded] = useState<{ identity: string; value: Texture } | null>(null);
    const identity = useTeamCanvasMediaUrl(object.storageKey, object.url || "");
    const texture = resolveDirectorDisplay(loaded, identity);
    useEffect(() => {
        let active = true;
        let owned: Texture | null = null;
        setLoaded(null);
        if (!identity) return () => { active = false; };
        new TextureLoader().load(identity, (next) => {
            if (!active) {
                next.dispose();
                return;
            }
            owned = next;
            setLoaded({ identity, value: next });
        }, undefined, () => active && setLoaded(null));
        return () => {
            active = false;
            owned?.dispose();
            owned = null;
        };
    }, [identity]);
    return (
        <mesh castShadow={object.castShadow}>
            <planeGeometry args={[1.6, 1]} />
            <meshBasicMaterial map={texture || undefined} color={texture ? "#ffffff" : selected ? "#2f8cff" : object.color} toneMapped={false} />
        </mesh>
    );
}
