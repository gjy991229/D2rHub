import type { PetFrame } from "./types";

function GoldStar({ x, y, size = 1 }: { x: number; y: number; size?: number }) {
  return <path transform={`translate(${x} ${y}) scale(${size})`}
    d="M0 -9 L3 -3 L9 -2 L5 2 L6 8 L0 5 L-6 8 L-5 2 L-9 -2 L-3 -3Z"
    fill="#ffda77" strokeWidth="1.7" />;
}

function Firework({ color, spark }: { color: string; spark: string }) {
  return <g fill="none" strokeWidth="3">
    <path d="M0 -7 V-15 M0 7 V15 M-7 0 H-15 M7 0 H15" stroke={color} />
    <path d="M-5 -5 L-9 -9 M5 -5 L9 -9 M5 5 L9 9 M-5 5 L-9 9" stroke={spark} />
    <circle r="3" stroke="none" fill="#ffca52" />
  </g>;
}

export function PetHolidayAccessory({ id, frame, head, pulse }: {
  id: string; frame: PetFrame; head?: string; pulse: string;
}) {
  const ground = frame === "up" ? undefined : "translate(-4 0)";
  switch (id) {
    case "santa-hat": return <g transform={head}>
      <path d="M73 45 Q77 9 128 15 Q149 20 158 40 L137 35 L141 51Z" fill="#d94349" />
      <path d="M111 40 Q127 37 126 23 Q140 29 144 38 L137 35 L141 51Z" fill="#af283b" stroke="none" />
      <path d="M91 33 Q99 24 111 22" fill="none" stroke="#ff8981" strokeWidth="3" />
      <path d="M75 41 Q82 38 92 41 Q114 45 134 45 Q148 44 145 55 Q145 61 133 60 Q103 60 74 54 Q67 51 75 41Z" fill="#fff7e8" />
      <path d="M78 48 Q103 54 135 54" fill="none" stroke="#ead8cb" strokeWidth="2.5" />
      <circle cx="156" cy="40" r="10" fill="#fff7e8" />
      <path d="M128 51 Q118 54 115 44 Q124 42 128 51 M128 51 Q124 41 134 38 Q137 46 128 51" fill="#399275" strokeWidth="1.4" />
      <circle cx="129" cy="52" r="4" fill="#e24a47" strokeWidth="1.5" />
    </g>;
    case "jingle-scarf": return <g transform={head}>
      <path d="M103 99 Q109 109 119 116 L127 108 Q119 104 114 95Z" fill="#237861" />
      <path d="M113 110 L119 104 M119 113 L124 108" stroke="#ffce7b" strokeWidth="3" />
      <path d="M72 89 Q95 98 125 91 L127 100 Q99 109 69 97Z" fill="#2c8969" />
      <path d="M82 94 L80 99 M92 96 L90 101 M111 96 L113 101 M120 94 L122 99" stroke="#f6d28c" strokeWidth="3" />
      <circle cx="101" cy="105" r="8" fill="#ffc252" />
      <path d="M96 105 H106 M101 105 V112" fill="none" />
      <path d="M97 102 L99 101" stroke="#fff4cf" />
    </g>;
    case "tree-lights": return <g transform={ground}>
      <path d="M23 97 C-7 122 197 127 185 97" stroke="#29634f" fill="none" strokeWidth="2.6" />
      {[[34, 112], [54, 116], [76, 119], [104, 120], [146, 117], [165, 114], [184, 106]].map(([x, y], i) =>
        <ellipse key={x} cx={x} cy={y} rx="3.5" ry="5" fill={["#ed5d54", "#ffc657", "#56bda2"][i % 3]} strokeWidth="1.5" />)}
      <g stroke="#7fbec8" fill="none" strokeWidth="2.4">
        <path d="M33 19 V39 M24 24 L42 34 M24 34 L42 24 M182 11 V25 M176 14 L188 22 M176 22 L188 14" />
        <circle cx="55" cy="15" r="1.5" /><circle cx="15" cy="45" r="1.5" />
      </g>
    </g>;
    case "ribbon-gift": return <g transform={pulse}>
      <rect x="179" y="68" width="24" height="22" rx="3" fill="#28876b" />
      <path d="M191 68 Q175 65 181 58 Q187 55 191 68 Q194 54 201 58 Q206 65 191 68" fill="#fbbd58" />
      <rect x="177" y="66" width="28" height="8" rx="2" fill="#e2524e" />
      <path d="M188 67 H194 V89 H188Z" fill="#ffd574" strokeWidth="1.4" />
    </g>;
    case "midnight-hat": return <g transform={head}>
      <g transform="rotate(9 110 47)">
        <path d="M88 48 L80 21 Q79 15 86 15 H133 Q140 15 139 21 L131 48Z" fill="#393764" />
        <path d="M89 21 H95 L98 41 H94Z" fill="#666097" stroke="none" />
        <path d="M86 36 Q108 40 133 36 L131 49 H88Z" fill="#e65054" />
        <path d="M87 36 Q108 40 133 36" fill="none" stroke="#ffcc60" strokeWidth="2.5" />
        <path d="M74 46 Q109 50 144 46 Q153 45 148 53 Q112 65 72 53 Q65 46 74 46Z" fill="#514c83" />
        <GoldStar x={123} y={41} />
      </g>
    </g>;
    case "gold-star-bow": return <g transform={head}>
      <path d="M99 101 L83 93 Q76 99 82 111 L100 105 L119 112 Q125 103 120 94 L103 100Z" fill="#d93c50" />
      <path d="M87 101 L97 103 M105 103 L116 102" stroke="#ff9e72" strokeWidth="2.5" />
      <GoldStar x={101} y={103} size={1.1} />
    </g>;
    case "fireworks-aura": return <g transform={ground}>
      <g transform={`translate(29 25) scale(${frame === "left" ? 1.3 : 1.1})`}>
        <Firework color="#ed6959" spark="#ffb635" />
      </g>
      <g transform={`translate(181 19) scale(${frame === "right" ? 1 : 0.8})`}>
        <Firework color="#9980d9" spark="#e76689" />
      </g>
      <path d="M19 107 Q104 134 189 107 M34 105 Q104 124 174 105" stroke="#e2a43d" fill="none" />
      <GoldStar x={49} y={115} size={0.7} />
      <GoldStar x={104} y={120} size={0.6} />
      <GoldStar x={159} y={115} size={0.7} />
    </g>;
    case "midnight-clock": return <g transform={pulse}>
      <path d="M182 65 Q174 59 182 55 Q189 52 190 60 M200 65 Q208 59 200 55 Q193 52 192 60" fill="#e45452" />
      <path d="M185 85 L182 90 M197 85 L200 90" strokeWidth="3" />
      <circle cx="191" cy="74" r="14" fill="#ffc355" />
      <circle cx="191" cy="74" r="10" fill="#fff4d7" strokeWidth="1.4" />
      <path d="M191 66 V74" />
      <path d="M183 74 h1 M198 74 h1 M191 81 v1" stroke="#b6803d" strokeWidth="1.5" />
      <circle cx="191" cy="74" r="1.7" fill="#d93c50" stroke="none" />
    </g>;
    default: return null;
  }
}
