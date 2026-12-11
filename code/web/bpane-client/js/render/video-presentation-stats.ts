/** Texture commits are not decoder submissions or physical display scanout. */
export type VideoPresentationStats = {
  decodedOutputs: number;
  supersededFrames: number;
  rejectedFrames: number;
  textureCommits: number;
  overlayClears: number;
  lastCommitAtMs: number;
  maxCommitGapMs: number;
};
