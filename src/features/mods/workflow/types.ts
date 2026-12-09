import type { AudioModSetupState } from "../../../store/types";
import type { AudioModFeatureSelection } from "../featureContract";

export type ModEdition = "CN" | "Global" | "Steam";
export type ModWorkflowOrigin = "library" | "recognition" | "room-automation";
export type ModRecipe =
  | { kind: "create"; source: string | null; name: string; replaceSource?: boolean }
  | { kind: "augment"; modName: string; rebuild?: boolean; sourceOverride?: string };

/** An explicit user intent. Background inspection never creates or changes it. */
export interface ModProcessingRequest {
  origin: ModWorkflowOrigin;
  accountId?: string;
  edition?: ModEdition;
  installationOnly?: boolean;
  source?: { name: string; processed: boolean };
  autoStart?: boolean;
}

export interface ModProcessingDraft {
  origin: ModWorkflowOrigin;
  accountId: string;
  edition: ModEdition;
  installationOnly?: boolean;
  recipe: ModRecipe;
  features: AudioModFeatureSelection;
}

export interface ModAppliedResult {
  origin: ModWorkflowOrigin;
  accountId: string;
  state: AudioModSetupState;
  installationEdition?: ModEdition;
}
