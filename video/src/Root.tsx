import React from "react";
import { Composition } from "remotion";
import T from "./timeline.json";
import { LsdTrip } from "./Video";

export const Root: React.FC = () => (
  <Composition id="LsdTrip" component={LsdTrip} durationInFrames={T.duration * T.fps} fps={T.fps} width={1920} height={1080} />
);
