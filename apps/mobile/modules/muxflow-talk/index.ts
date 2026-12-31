import { requireOptionalNativeModule } from "expo";

import type { NativeTalkModule } from "../../src/features/talk/native";

/** Talk mode's native audio engine. Android only; null where it is not built in. */
export default requireOptionalNativeModule<NativeTalkModule>("MuxflowTalk");
