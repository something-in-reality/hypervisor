#version 450
layout(location = 0) flat in vec3 flat_colour;
layout(location = 0) out vec4 colour;
void main() {
   colour = vec4(flat_colour, 1.0);
}
