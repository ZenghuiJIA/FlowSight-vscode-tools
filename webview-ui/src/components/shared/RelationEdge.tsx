import React from "react";
import {
  BaseEdge,
  EdgeLabelRenderer,
  EdgeProps,
  getSmoothStepPath,
} from "@xyflow/react";
import { EdgeKind, EdgeRelationType } from "../../types";

export interface RelationEdgeCustomData extends Record<string, unknown> {
  kind: EdgeKind;
  relationType: EdgeRelationType;
  label?: string | null;
  registeredAt?: string | null;
  conditions?: string[];
  isCriticalPath?: boolean;
  isRecursion?: boolean;
  isHighlighted?: boolean;
  isDimmed?: boolean;
  labelOffsetY?: number;
}

export const RelationEdge: React.FC<EdgeProps> = React.memo(({
  sourceX,
  sourceY,
  targetX,
  targetY,
  sourcePosition,
  targetPosition,
  markerEnd,
  data,
  selected,
}) => {
  const edgeData = data as RelationEdgeCustomData | undefined;
  const [edgePath, labelX, labelY] = getSmoothStepPath({
    sourceX,
    sourceY,
    sourcePosition,
    targetX,
    targetY,
    targetPosition,
    borderRadius: 6,
  });

  const kind = edgeData?.kind ?? "DIRECT";
  const isCritical = Boolean(edgeData?.isCriticalPath);
  const isRec = Boolean(edgeData?.isRecursion);
  const isHighlighted = Boolean(edgeData?.isHighlighted);
  const isDimmed = Boolean(edgeData?.isDimmed);

  let stroke = "var(--fs-edge-direct, #64748b)";
  let dash: string | undefined;
  let animated = false;

  if (isCritical) {
    stroke = "var(--fs-edge-crit, #ef4444)";
  } else if (isRec) {
    stroke = "var(--fs-edge-rec, #d946ef)";
    dash = "5 4";
    animated = true;
  } else if (kind === "OPS_TABLE") {
    stroke = "var(--fs-edge-ops, #22d3ee)";
    dash = "6 4";
    animated = true;
  } else if (kind === "ASYNC_CALLBACK") {
    stroke = "var(--fs-edge-cb, #f59e0b)";
    dash = "5 4";
    animated = true;
  } else if (kind === "WEAK_OVERRIDE") {
    stroke = "var(--fs-edge-weak, #c084fc)";
    dash = "4 4";
  } else if (kind === "VIRTUAL_DISPATCH") {
    stroke = "var(--fs-edge-virt, #34d399)";
    dash = "6 3";
    animated = true;
  }

  const labelText = edgeData?.label;
  const showLabel =
    Boolean(labelText) &&
    (kind !== "DIRECT" || Boolean(selected) || isHighlighted);

  return (
    <>
      <BaseEdge
        path={edgePath}
        markerEnd={markerEnd}
        className={animated ? "fs-edge-animated" : undefined}
        style={{
          stroke,
          strokeWidth: isCritical ? 3 : isHighlighted || selected ? 2.5 : 1.5,
          strokeDasharray: dash,
          opacity: isDimmed ? 0.32 : 1,
          transition: "opacity 120ms ease, stroke-width 120ms ease",
        }}
      />
      {showLabel && labelText && (
        <EdgeLabelRenderer>
          <div
            style={{
              position: "absolute",
              transform: `translate(-50%, -50%) translate(${labelX}px,${
                labelY + (edgeData?.labelOffsetY ?? 0)
              }px)`,
              pointerEvents: "none",
              opacity: isDimmed ? 0.42 : 1,
            }}
            title={
              [
                edgeData?.registeredAt ? `溯源: ${edgeData.registeredAt}` : "",
                edgeData?.conditions?.length
                  ? `条件: ${edgeData.conditions.join(" && ")}`
                  : "",
              ]
                .filter(Boolean)
                .join("\n") || labelText
            }
            className="nodrag nopan max-w-[148px] truncate rounded border border-[var(--fs-border)] bg-[var(--fs-panel)]/95 px-1.5 py-0.5 font-mono text-[9px] text-[var(--fs-fg)] shadow"
          >
            {labelText}
          </div>
        </EdgeLabelRenderer>
      )}
    </>
  );
});
