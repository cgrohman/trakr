# The simulator area

How we describe the space, and where the cameras go. There is a 3D model with the
same names and axes: the design "Golf simulator area" in Cori's Pi workspace.

## Golfer

**Cori plays right-handed.** Facing the net, that means standing left of the ball and
facing right. The left side leads (nearest the net); the right side trails.

## Directions

Everything is measured from the **ball**, on top of the mat.

| Axis | + | - |
|---|---|---|
| Y, downrange | toward the net | back, behind the golfer |
| X, sideways (as seen facing the net) | right | left |
| Z, up | above the mat | |

"2 m right" means +2 m X. Say "golfer's left" when you mean the body.

## Camera positions

Positions are the lens, for a golfer up to about 1.8 m tall.

| | Face-on | Down the line |
|---|---|---|
| Camera | PS4, 120 fps | C920 webcam, 30 fps |
| X | +2.0 m | -0.4 m, in line with the hands |
| Y | 0, level with the ball | -3.1 m |
| Z | 0.95 m, about belt height | 0.95 m, about belt height |
| Points | -X, straight at the chest | +Y, straight at the net |
| Tilt | 2 degrees up | 2 degrees up |
| Distance to golfer | 2.8 m | 3.0 m |
| Closest that fits the whole swing | 2.3 m | 2.85 m |

- **Square and level matter most.** Turning or tilting a camera skews every angle
  measured from it.
- Too little room: move the camera back before raising it, and do not go closer
  than the limits above. Taller golfers need more (1.8 m is a guess for Cori).
- The cameras only have to see the body and hands. The club head may leave the
  picture.

The distances come from the lenses: the C920 sees 43.3 degrees vertically, and the
PS4 camera 52, taking its published 85 degrees as the diagonal. They leave room for
hands 2.2 m up. Coaching guides agree on the rest: V1 Sports puts both cameras at belt
height, 10 to 12 feet (3.0 to 3.7 m) away, the face-on one level with the ball and the
other centred on the hands. It wants the club head in the picture too, which needs
more distance than we do.

**Not yet checked with the real cameras in these places.** On 2026-12-31 both were
behind the ball, about 1.9 m back, looking at the net.

## Sizes

All estimated from camera pictures on 2026-12-31, scaled by the ball and the
SkyTrak. Replace each with a tape measurement and mark it measured.

| What | Size | Status |
|---|---|---|
| Ball to net | 1.8 m | estimate |
| Net, width x height | 2.13 x 2.13 m | estimate |
| Mat, width x length | 1.22 x 1.52 m | estimate |
| Ball to right edge of mat | 0.32 m | estimate |
| Ball to front edge of mat | 0.55 m | estimate |
| Ball to SkyTrak | 0.33 m right | its nominal distance |
| Ball to white cabinet | 1.35 m left | estimate; check backswing room |
| Ball to left wall | 3.4 m | estimate |
| Ball to garage door, on the right | 2.7 m | estimate; the side is confirmed |
| Clear space behind the ball | 3.4 m | estimate; limits how far back the webcam goes |
| Ceiling | | unknown |
| Cori's height | 1.8 m | estimate |

## Sources

- C920 lens: https://support.logi.com/hc/en-us/articles/360023307294
- PS4 camera lens: https://en.wikipedia.org/wiki/PlayStation_Camera
- Filming a swing: https://www.v1sports.com/blog/how-to-film-your-golf-swing and
  https://skillest.com/blog/how-to-record-your-golf-swing/
